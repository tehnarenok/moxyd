//! Every result is verified before it is printed, so that a mistake is an error
//! here and not a 401, 403 or 404 later.

use std::time::{Duration, SystemTime};

use moxyd_auth::{
    Grant, Issuer, IssuerKey, MediaType, ObjectId, ObjectPath, Op, Param, Scope, Signer, Target,
    TargetTenant, Tenant, Upload, UploadPath, UrlName, Verifier,
};
use moxyd_config::Config;

use super::{check::urls, print};
use crate::{
    args::{Area, SignArgs, TokenCommand},
    config,
    error::{Error, Result},
};

/// Of a template, for the check of its signature. It covers every name.
const ANY_VARIANT: &str = "any";

pub fn token(command: TokenCommand) -> Result<()> {
    let result = match command {
        TokenCommand::Read {
            areas,
            lifetime,
            sign,
        } => Context::new(&sign)?.read(areas, lifetime),
        TokenCommand::Write {
            area,
            media,
            max_size,
            lifetime,
            url,
            many,
            sign,
        } => {
            let context = Context::new(&sign)?;
            let path = context.upload_path(&area, media.into())?;
            let token = context.write(area, media.into(), max_size, lifetime, many)?;
            match url {
                true => Ok(format!("{}?token={token}", context.upload_url(&path)?)),
                false => Ok(token),
            }
        }
        TokenCommand::Url {
            url,
            lifetime,
            sign,
        } => Context::new(&sign)?.url(&url, lifetime),
    };
    print(&result?)
}

struct Context {
    config: Config,
    /// Of the key that signs.
    issuer: Issuer,
    signer: Signer,
    verifier: Verifier,
    now: SystemTime,
}

impl Context {
    fn new(args: &SignArgs) -> Result<Self> {
        let config = config::read(&args.config)?;
        // Also finds invalid keys, before one is chosen.
        let verifier = Verifier::new(config.core.issuers.clone())?;
        let (issuer, key) = choose_key(&config.core.issuers, args.key.as_deref())?;
        Ok(Self {
            issuer: issuer.clone(),
            signer: Signer::new(&key.id, key.secret.clone())?,
            verifier,
            now: SystemTime::now(),
            config,
        })
    }

    fn read(&self, areas: Vec<Area>, lifetime: Duration) -> Result<String> {
        for area in &areas {
            area.check(&self.config)?;
        }
        let grants: Vec<Grant> = areas
            .into_iter()
            .map(|Area { bucket, scope }| Grant { bucket, scope })
            .collect();
        let token = self.signer.read_token(&grants, lifetime, self.now)?;

        let access = self.verifier.read_token(&token, self.now)?;
        for grant in &grants {
            let allowed = match target(&grant.bucket, &grant.scope) {
                Some(target) => access.allows(&target),
                None => self.allows_any(grant),
            };
            if !allowed {
                return Err(self.not_allowed(Op::Read, &grant.bucket, &grant.scope));
            }
        }
        Ok(token)
    }

    fn write(
        &self,
        area: Area,
        media: MediaType,
        max_size: Option<u64>,
        lifetime: Duration,
        many: bool,
    ) -> Result<String> {
        let upload = Upload {
            bucket: area.bucket,
            scope: area.scope,
            media,
            max_size,
        };
        let (op, token) = match many {
            true => (
                Op::WriteMany,
                self.signer
                    .reusable_write_token(&upload, lifetime, self.now)?,
            ),
            false => (
                Op::Write,
                self.signer.write_token(&upload, lifetime, self.now)?,
            ),
        };

        let access = self.verifier.write_token(&token, self.now)?;
        match target(&upload.bucket, &upload.scope) {
            Some(target) if access.allows(&target, media) => Ok(token),
            _ => Err(self.not_allowed(op, &upload.bucket, &upload.scope)),
        }
    }

    fn url(&self, url: &str, lifetime: Duration) -> Result<String> {
        let url = urls(&self.config.proxy)?.parse(url)?;
        let object = url.object();
        let area = Area {
            bucket: object.bucket.clone(),
            scope: scope(object.tenant.as_ref()),
        };
        area.check(&self.config)?;
        self.check_media(&area.bucket, object.media)?;
        self.check_name(object, url.name())?;

        let signed = self.signer.sign_url(&url, lifetime, self.now)?;
        let (_, query) = signed.split_once('?').unwrap_or_default();
        let path = ObjectPath {
            object: object.clone(),
            name: match url.name() {
                UrlName::Template => UrlName::Variant(ANY_VARIANT.into()),
                name => name.clone(),
            },
        };
        let access = self
            .verifier
            .signed_url(&path, query, self.now)
            .ok_or_else(|| Error::Failed("the URL was not signed".into()))?
            .map_err(|err| match err {
                moxyd_auth::Error::InvalidLifetime { .. } => Error::invalid(format!(
                    "{err}. The lifetime of a signed URL is rounded up by one hour"
                )),
                err => err.into(),
            })?;
        match access.allowed() {
            true => Ok(signed),
            false => Err(self.not_allowed(Op::ReadUrl, &area.bucket, &area.scope)),
        }
    }

    /// Also checks that uploads there are possible.
    fn upload_path(&self, area: &Area, media: MediaType) -> Result<UploadPath> {
        area.check(&self.config)?;
        self.check_media(&area.bucket, media)?;
        let tenant = match &area.scope {
            Scope::NoTenant if self.config.core.buckets[&area.bucket].require_tenant => {
                let bucket = &area.bucket;
                let reason = format!("uploads to the bucket `{bucket}` need a tenant");
                return Err(Error::invalid(reason));
            }
            Scope::NoTenant => None,
            Scope::Tenant {
                name,
                param: Param::None,
            } => Some((name, None)),
            Scope::Tenant {
                name,
                param: Param::Exact(value),
            } => Some((name, Some(value.clone()))),
            Scope::Any | Scope::Tenant { .. } => {
                return Err(Error::invalid("`*` is only for reading"));
            }
        };
        Ok(UploadPath {
            bucket: area.bucket.clone(),
            tenant: tenant.map(|(name, value)| Tenant {
                name: name.clone(),
                value,
            }),
            media,
        })
    }

    fn upload_url(&self, path: &UploadPath) -> Result<String> {
        Ok(urls(&self.config.proxy)?.build_upload(path)?)
    }

    /// The bucket exists.
    fn check_media(&self, bucket: &str, media: MediaType) -> Result<()> {
        let settings = &self.config.core.buckets[bucket];
        let (enabled, name) = match media {
            MediaType::Files => (settings.files.is_some(), "files"),
            MediaType::Images => (settings.images.is_some(), "images"),
        };
        match enabled {
            true => Ok(()),
            false => Err(Error::invalid(format!(
                "`{name}` are not enabled in the bucket `{bucket}`"
            ))),
        }
    }

    /// The bucket and the tenant exist, and the media is enabled. Everything
    /// that is refused here would be a 404.
    fn check_name(&self, object: &ObjectId, name: &UrlName) -> Result<()> {
        let bucket = &self.config.core.buckets[&object.bucket];
        // Files have only `_orig`, and it can always be read.
        let Some(images) = bucket
            .images
            .as_ref()
            .filter(|_| object.media == MediaType::Images)
        else {
            return Ok(());
        };
        let access = match &object.tenant {
            None => &bucket.no_tenant,
            Some(tenant) => &bucket.tenants[&tenant.name].access,
        };
        match name {
            UrlName::Orig if !access.serve_orig => Err(Error::invalid(
                "original images are not served here, that needs `serve_orig`",
            )),
            UrlName::Variant(name) if !images.has_variant(name) => Err(Error::invalid(format!(
                "there is no variant `{name}` in the bucket `{}`",
                object.bucket
            ))),
            _ => Ok(()),
        }
    }

    /// For grants with `*`. Which objects they cover in the end depends on every
    /// rule, so this only looks for one that allows it at all.
    fn allows_any(&self, grant: &Grant) -> bool {
        self.issuer.allow.iter().any(|rule| {
            rule.bucket == grant.bucket
                && rule.any_param
                && rule.ops.contains(&Op::Read)
                && match &grant.scope {
                    Scope::Tenant { name, .. } => rule.tenants.contains(name),
                    _ => true,
                }
        })
    }

    fn not_allowed(&self, op: Op, bucket: &str, scope: &Scope) -> Error {
        let area = match scope {
            Scope::NoTenant => bucket.into(),
            Scope::Any => format!("{bucket}/*"),
            Scope::Tenant { name, param } => match param {
                Param::None => format!("{bucket}/{name}"),
                Param::Exact(value) => format!("{bucket}/{name}/{value}"),
                Param::Any => format!("{bucket}/{name}/*"),
            },
        };
        let hint = match target(bucket, scope) {
            Some(_) => "",
            None => ", `*` needs a rule with `any_param`",
        };
        Error::invalid(format!(
            "the rules of the issuer `{}` do not allow `{}` for `{area}`{hint}",
            self.issuer.name,
            op.name()
        ))
    }
}

pub fn choose_key<'a>(
    issuers: &'a [Issuer],
    id: Option<&str>,
) -> Result<(&'a Issuer, &'a IssuerKey)> {
    let keys = || {
        issuers
            .iter()
            .flat_map(|issuer| issuer.keys.iter().map(move |key| (issuer, key)))
    };
    let mut ids: Vec<_> = keys().map(|(_, key)| format!("`{}`", key.id)).collect();
    ids.sort();
    let ids = ids.join(", ");

    let mut matching = keys().filter(|(_, key)| id.is_none_or(|id| key.id == id));
    match (matching.next(), matching.next(), id) {
        (Some(found), None, _) => Ok(found),
        (Some(_), Some(_), _) => Err(Error::invalid(format!(
            "the config has several keys, choose one with `--key`: {ids}"
        ))),
        (None, _, Some(id)) if !ids.is_empty() => Err(Error::invalid(format!(
            "there is no key `{id}`, only {ids}"
        ))),
        (None, ..) => Err(Error::invalid("the config has no keys in `issuers`")),
    }
}

/// `None` if the scope covers more than one place.
fn target<'a>(bucket: &'a str, scope: &'a Scope) -> Option<Target<'a>> {
    let tenant = match scope {
        Scope::NoTenant => None,
        Scope::Tenant { name, param } => Some(TargetTenant {
            name,
            value: match param {
                Param::None => None,
                Param::Exact(value) => Some(value),
                Param::Any => return None,
            },
        }),
        Scope::Any => return None,
    };
    Some(Target { bucket, tenant })
}

fn scope(tenant: Option<&Tenant>) -> Scope {
    match tenant {
        None => Scope::NoTenant,
        Some(tenant) => Scope::Tenant {
            name: tenant.name.clone(),
            param: tenant.value.clone().map_or(Param::None, Param::Exact),
        },
    }
}
