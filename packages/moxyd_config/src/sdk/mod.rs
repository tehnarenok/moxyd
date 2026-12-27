//! What a backend has to know, for `moxyd_sdk`.

use std::collections::BTreeSet;

use moxyd_auth::{Issuer, Op};
use moxyd_core::{Access, Images, Visibility};
use moxyd_sdk::config::{self as sdk, Place};

use crate::Config;

/// In the order of the root spec.
pub const OPS: [Op; 5] = [Op::Read, Op::ReadUrl, Op::Write, Op::WriteMany, Op::Delete];

/// What an issuer may do in one place, from all of its rules.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Rights {
    /// Sorted like `OPS`.
    pub ops: Vec<Op>,
    /// All values at once. Only for reading.
    pub read_any: bool,
}

impl Rights {
    pub fn new(issuer: &Issuer, bucket: &str, tenant: Option<&str>) -> Self {
        let rules = issuer.allow.iter().filter(|rule| {
            rule.bucket == bucket
                && match tenant {
                    None => rule.no_tenant,
                    Some(tenant) => rule.tenants.iter().any(|name| name == tenant),
                }
        });
        let mut rights = Self::default();
        for rule in rules {
            rights.read_any |= rule.any_param && rule.ops.contains(&Op::Read);
            rights.ops.extend(&rule.ops);
        }
        rights.ops = OPS
            .into_iter()
            .filter(|op| rights.ops.contains(op))
            .collect();
        rights
    }
}

impl Config {
    /// What the backend with this issuer needs, without its secret. Only places
    /// for which it has a rule. `None` if there is no such issuer, or if it does
    /// not have this key.
    pub fn for_sdk(&self, issuer: &str, key_id: &str) -> Option<moxyd_sdk::Config> {
        let issuer = self
            .core
            .issuers
            .iter()
            .find(|found| found.name == issuer)?;
        issuer.keys.iter().find(|key| key.id == key_id)?;
        Some(self.sdk_config(issuer, key_id))
    }

    pub(crate) fn sdk_config(&self, issuer: &Issuer, key_id: &str) -> moxyd_sdk::Config {
        let max = &issuer.max_lifetime;
        let buckets = self.core.buckets.iter().filter_map(|(name, bucket)| {
            let place = |tenant: Option<&str>, access: &Access| {
                let Rights { mut ops, read_any } = Rights::new(issuer, name, tenant);
                if tenant.is_none() && bucket.require_tenant {
                    // Every upload would be refused. Older objects can be there.
                    ops.retain(|op| !matches!(op, Op::Write | Op::WriteMany));
                }
                (!ops.is_empty()).then(|| Place {
                    public: access.visibility == Visibility::Public,
                    serve_orig: access.serve_orig,
                    ops,
                    read_any,
                })
            };
            let no_tenant = place(None, &bucket.no_tenant);
            let tenants: std::collections::BTreeMap<_, _> = bucket
                .tenants
                .iter()
                .filter_map(|(name, tenant)| {
                    let parameter = tenant.parameter.as_ref();
                    let settings = sdk::Tenant {
                        place: place(Some(name), &tenant.access)?,
                        parameter: parameter.map(|parameter| sdk::Parameter {
                            name: parameter.name().into(),
                            pattern: parameter.pattern().into(),
                        }),
                    };
                    Some((name.clone(), settings))
                })
                .collect();
            if no_tenant.is_none() && tenants.is_empty() {
                return None;
            }
            let settings = sdk::Bucket {
                public_url: self.proxy.buckets[name].public_url.clone(),
                files: bucket.files.as_ref().map(|_| sdk::Files {}),
                images: bucket.images.as_ref().map(images),
                no_tenant,
                tenants,
            };
            Some((name.clone(), settings))
        });
        moxyd_sdk::Config {
            version: sdk::VERSION,
            key_id: key_id.into(),
            cookie: self.proxy.cookie.clone(),
            max_lifetime: sdk::MaxLifetime {
                read: Some(max.read.as_secs()),
                read_url: Some(max.read_url.as_secs()),
                write: Some(max.write.as_secs()),
            },
            buckets: buckets.collect(),
        }
    }
}

fn images(images: &Images) -> sdk::Images {
    let variants = images.variants.iter().map(|(name, variant)| {
        let outputs = variant.outputs.values().flatten();
        let formats: BTreeSet<_> = outputs.map(|output| output.format.name()).collect();
        let formats = formats.into_iter().map(Into::into).collect();
        (name.clone(), formats)
    });
    sdk::Images {
        variants: variants.collect(),
    }
}
