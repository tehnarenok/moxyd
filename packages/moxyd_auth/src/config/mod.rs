//! Who may issue what. Field names follow the root `SPEC.md`, section 2. The
//! contents are checked by `Verifier::new`.

#[cfg(feature = "serde")]
mod de;

use std::time::Duration;

#[cfg(feature = "serde")]
pub use de::Issuers;

use moxyd_types::is_name;
#[cfg(feature = "serde")]
use moxyd_types::units;

use crate::{
    access::{Grant, Target},
    error::{Error, Result},
    keys::Secret,
};

const HOUR: Duration = Duration::from_secs(3600);

#[derive(Clone, Debug)]
pub struct Issuer {
    /// Only for logs.
    pub name: String,
    pub keys: Vec<IssuerKey>,
    pub max_lifetime: MaxLifetime,
    /// Access exists if one of the rules allows it. Without rules, the issuer is
    /// turned off.
    pub allow: Vec<Rule>,
}

#[derive(Clone, Debug)]
#[cfg_attr(feature = "serde", derive(serde::Deserialize))]
#[cfg_attr(
    feature = "serde",
    serde(deny_unknown_fields, expecting = "settings `id` and `secret`")
)]
pub struct IssuerKey {
    pub id: String,
    pub secret: Secret,
}

/// Longest time from issuing to expiry.
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Deserialize))]
#[cfg_attr(
    feature = "serde",
    serde(
        default,
        deny_unknown_fields,
        expecting = "settings such as `read: 24h`"
    )
)]
pub struct MaxLifetime {
    #[cfg_attr(feature = "serde", serde(deserialize_with = "units::duration"))]
    pub read: Duration,
    #[cfg_attr(feature = "serde", serde(deserialize_with = "units::duration"))]
    pub write: Duration,
    #[cfg_attr(feature = "serde", serde(deserialize_with = "units::duration"))]
    pub delete: Duration,
    /// Signed URLs. Includes the step that they are rounded to.
    #[cfg_attr(feature = "serde", serde(deserialize_with = "units::duration"))]
    pub url: Duration,
}

impl Default for MaxLifetime {
    fn default() -> Self {
        Self {
            read: 24 * HOUR,
            write: HOUR,
            delete: Duration::from_secs(300),
            url: 7 * 24 * HOUR,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Deserialize))]
#[cfg_attr(
    feature = "serde",
    serde(
        deny_unknown_fields,
        expecting = "settings such as `bucket`, `no_tenant`, `tenants` and `ops`"
    )
)]
pub struct Rule {
    pub bucket: String,
    /// Objects without a tenant.
    #[cfg_attr(feature = "serde", serde(default))]
    pub no_tenant: bool,
    /// Objects of these tenants.
    #[cfg_attr(feature = "serde", serde(default))]
    pub tenants: Vec<String>,
    /// Allows `Scope::Any` and `Param::Any`, that is read access to all users
    /// at once.
    #[cfg_attr(feature = "serde", serde(default))]
    pub any_param: bool,
    pub ops: Vec<Op>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(rename_all = "lowercase"))]
pub enum Op {
    /// Signed URLs too.
    Read,
    Write,
    Delete,
}

impl MaxLifetime {
    pub(crate) fn longest(&self) -> Duration {
        self.read.max(self.write).max(self.delete).max(self.url)
    }
}

impl Issuer {
    /// Keys are checked by `Verifier::new`, because their ids are unique across
    /// issuers.
    pub(crate) fn validate(&self) -> Result<()> {
        let fail = |reason: String| {
            Err(Error::InvalidConfig(format!(
                "issuer {:?}: {reason}",
                self.name
            )))
        };

        if self.keys.is_empty() {
            return fail("no keys".into());
        }

        let max = &self.max_lifetime;
        for (name, lifetime) in [
            ("read", max.read),
            ("write", max.write),
            ("delete", max.delete),
            ("url", max.url),
        ] {
            if lifetime.as_secs() == 0 {
                return fail(format!("`max_lifetime.{name}` is below one second"));
            }
        }

        for rule in &self.allow {
            if !is_name(&rule.bucket) {
                return fail(format!("invalid bucket name {:?}", rule.bucket));
            }
            // Both never match, which would show only as a 403 later.
            if rule.ops.is_empty() {
                return fail(format!("a rule for bucket {:?} has no `ops`", rule.bucket));
            }
            if !rule.no_tenant && rule.tenants.is_empty() {
                return fail(format!(
                    "a rule for bucket {:?} needs `no_tenant: true` or `tenants`",
                    rule.bucket
                ));
            }
            if let Some(name) = rule.tenants.iter().find(|name| !is_name(name)) {
                return fail(format!("invalid tenant name {name:?}"));
            }
        }

        Ok(())
    }

    /// Whether one rule covers the target, and `any_param` where it is needed.
    pub(crate) fn allows(&self, op: Op, target: &Target, through_any: bool) -> bool {
        self.allow.iter().any(|rule| {
            rule.bucket == target.bucket
                && rule.ops.contains(&op)
                && (rule.any_param || !through_any)
                && match target.tenant {
                    None => rule.no_tenant,
                    Some(tenant) => rule.tenants.iter().any(|name| name == tenant.name),
                }
        })
    }

    /// Whether the grant and one rule both cover the target.
    pub(crate) fn allows_through(&self, op: Op, target: &Target, grant: &Grant) -> bool {
        grant.bucket == target.bucket
            && grant.scope.covers(target.tenant)
            && self.allows(op, target, grant.scope.has_any())
    }
}
