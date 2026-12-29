//! Who may do what. Decided without the storage.

use std::{
    collections::HashMap,
    fmt,
    sync::Arc,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use moxyd_auth::{Issuer, ObjectPath, Target, UploadPath, UrlName, Verifier};
use moxyd_image::OutputFormat;
use moxyd_storage::{MediaType, ObjectId, Tenant, TokenName};
use moxyd_types::{is_name, is_value};
use uuid::Uuid;

use crate::{
    config::{self, Access, Files, SourceLimit, Visibility},
    error::{Error, Result},
    read::{Choices, Content, Wanted},
    types,
};

/// As they were in the request, unchecked.
#[derive(Clone, Default)]
pub struct Credentials<'a> {
    /// Without the `?`. May contain a signature.
    pub query: &'a str,
    /// `token` of the query.
    pub upload_token: Option<&'a str>,
    /// The caller limits their number.
    pub cookies: Vec<&'a str>,
}

/// Hides everything: whoever has them has the access.
impl fmt::Debug for Credentials<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Credentials(..)")
    }
}

/// Why something may be read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GrantedBy {
    Public,
    SignedUrl,
    Token,
}

/// The config of all buckets, and the secrets of all issuers.
pub struct Rules {
    verifier: Verifier,
    buckets: HashMap<String, Bucket>,
}

struct Bucket {
    config: config::Bucket,
    files: Option<Arc<Files>>,
    images: Option<Arc<ImageRules>>,
}

#[derive(Debug)]
pub struct ImageRules {
    pub max_size: SourceLimit,
    pub max_pixels: SourceLimit,
    pub variants: HashMap<String, Arc<Choices>>,
}

/// An allowed request to read.
#[derive(Debug)]
pub struct Opened {
    pub grant: GrantedBy,
    pub expires_at: Option<SystemTime>,
    pub content: Content,
}

/// An allowed upload.
#[derive(Debug)]
pub struct AllowedUpload {
    /// The smaller limit of the config and the token. For images, the one of the
    /// config is the largest of all formats.
    pub max_size: u64,
    /// `None` if the token can be used until it expires.
    pub once: Option<TokenName>,
    pub rules: UploadRules,
}

#[derive(Debug)]
pub enum UploadRules {
    Files(Arc<Files>),
    Images {
        images: Arc<ImageRules>,
        serve_orig: bool,
    },
}

impl Rules {
    pub fn new(issuers: Vec<Issuer>, buckets: HashMap<String, config::Bucket>) -> Result<Self> {
        let verifier = Verifier::new(issuers).map_err(|err| {
            Error::InvalidConfig(match err {
                moxyd_auth::Error::InvalidConfig(reason) => reason,
                err => err.to_string(),
            })
        })?;
        let buckets = buckets
            .into_iter()
            .map(|(name, bucket)| match Bucket::new(bucket) {
                Ok(bucket) => Ok((name, bucket)),
                Err(Error::InvalidConfig(reason)) => {
                    Err(Error::InvalidConfig(format!("bucket {name:?}: {reason}")))
                }
                Err(err) => Err(err),
            })
            .collect::<Result<_>>()?;
        Ok(Self { verifier, buckets })
    }

    pub fn open(
        &self,
        path: &ObjectPath,
        credentials: &Credentials,
        accepted: &[OutputFormat],
        now: SystemTime,
    ) -> Result<Opened> {
        let object = &path.object;
        let (bucket, access) = self.locate(&object.bucket, object.tenant.as_ref(), object.media)?;

        let (grant, granted_until) = match access.visibility {
            Visibility::Public => (GrantedBy::Public, None),
            Visibility::Private => match self.verifier.signed_url(path, credentials.query, now) {
                Some(signed) => {
                    let signed = signed.map_err(unauthorized)?;
                    if !signed.allowed() {
                        return Err(Error::Forbidden);
                    }
                    (GrantedBy::SignedUrl, Some(signed.expires_at()))
                }
                None => {
                    let until = self.check_cookies(&path.target(), credentials, now)?;
                    (GrantedBy::Token, Some(until))
                }
            },
        };

        let expiry = check_ttl(object, access, now)?;
        let content = match (&path.name, object.media) {
            (UrlName::Orig, MediaType::Images) if !access.serve_orig => {
                return Err(Error::NotFound);
            }
            (UrlName::Orig, _) => Content::Orig,
            (UrlName::Variant(name), MediaType::Images) => {
                let images = bucket.images.as_ref().ok_or(Error::NotFound)?;
                images.open(name, accepted).ok_or(Error::NotFound)?
            }
            (UrlName::Variant(_), MediaType::Files) | (UrlName::Template, _) => {
                return Err(Error::NotFound);
            }
        };

        Ok(Opened {
            grant,
            expires_at: [expiry, granted_until].into_iter().flatten().min(),
            content,
        })
    }

    pub fn exists(
        &self,
        object: &ObjectId,
        credentials: &Credentials,
        now: SystemTime,
    ) -> Result<()> {
        let (_, access) = self.locate(&object.bucket, object.tenant.as_ref(), object.media)?;
        if access.visibility == Visibility::Private {
            match self.verifier.signed_exists(object, credentials.query, now) {
                Some(signed) => {
                    if !signed.map_err(unauthorized)?.allowed() {
                        return Err(Error::Forbidden);
                    }
                }
                None => {
                    // Any name: a token does not see it.
                    let path = ObjectPath {
                        object: object.clone(),
                        name: UrlName::Orig,
                    };
                    self.check_cookies(&path.target(), credentials, now)?;
                }
            }
        }
        check_ttl(object, access, now)?;
        Ok(())
    }

    pub fn upload(
        &self,
        path: &UploadPath,
        credentials: &Credentials,
        now: SystemTime,
    ) -> Result<AllowedUpload> {
        let (bucket, access) = self.locate(&path.bucket, path.tenant.as_ref(), path.media)?;
        if bucket.config.require_tenant && path.tenant.is_none() {
            return Err(Error::BadRequest("uploads to this bucket need a tenant"));
        }

        let token = credentials.upload_token.ok_or(Error::Unauthorized(None))?;
        let token = self
            .verifier
            .write_token(token, now)
            .map_err(unauthorized)?;
        if !token.allows(&path.target(), path.media) {
            return Err(Error::Forbidden);
        }

        let (max_size, rules) = match path.media {
            MediaType::Files => {
                let files = bucket.files.clone().ok_or(Error::NotFound)?;
                (files.max_size, UploadRules::Files(files))
            }
            MediaType::Images => {
                let images = bucket.images.clone().ok_or(Error::NotFound)?;
                let serve_orig = access.serve_orig;
                (
                    images.max_size.largest(),
                    UploadRules::Images { images, serve_orig },
                )
            }
        };
        Ok(AllowedUpload {
            max_size: token.max_size().map_or(max_size, |max| max.min(max_size)),
            once: token.once().map(|once| TokenName {
                day: once.day,
                hash: once.hash,
            }),
            rules,
        })
    }

    /// Bucket, media type and tenant. `NotFound` if the config has no such place.
    fn locate(
        &self,
        bucket: &str,
        tenant: Option<&Tenant>,
        media: MediaType,
    ) -> Result<(&Bucket, &Access)> {
        let bucket = self.buckets.get(bucket).ok_or(Error::NotFound)?;
        let enabled = match media {
            MediaType::Files => bucket.files.is_some(),
            MediaType::Images => bucket.images.is_some(),
        };
        if !enabled {
            return Err(Error::NotFound);
        }

        let Some(tenant) = tenant else {
            return Ok((bucket, &bucket.config.no_tenant));
        };
        let config = bucket
            .config
            .tenants
            .get(&tenant.name)
            .ok_or(Error::NotFound)?;
        let value_is_valid = match (&config.parameter, &tenant.value) {
            (None, None) => true,
            // The pattern may allow more than a path can hold.
            (Some(parameter), Some(value)) => is_value(value) && parameter.matches(value),
            _ => false,
        };
        match value_is_valid {
            true => Ok((bucket, &config.access)),
            false => Err(Error::NotFound),
        }
    }

    /// Returns when the access ends. One cookie that covers the target is
    /// enough, but grants of different ones are not combined.
    fn check_cookies(
        &self,
        target: &Target,
        credentials: &Credentials,
        now: SystemTime,
    ) -> Result<SystemTime> {
        let mut reason = None;
        let mut any_valid = false;
        for cookie in &credentials.cookies {
            match self.verifier.read_token(cookie, now) {
                Ok(token) if token.allows(target) => return Ok(token.expires_at()),
                Ok(_) => any_valid = true,
                Err(err) => {
                    reason.get_or_insert(err);
                }
            }
        }
        match any_valid {
            true => Err(Error::Forbidden),
            false => Err(Error::Unauthorized(reason)),
        }
    }
}

impl Bucket {
    fn new(mut config: config::Bucket) -> Result<Self> {
        let files = config.files.take();
        if let Some(allow) = files.as_ref().and_then(|files| files.allow.as_ref())
            && let Some(name) = allow.iter().find(|name| types::by_name(name).is_none())
        {
            return Err(Error::InvalidConfig(format!(
                "`files.allow` has the unknown type {name:?}"
            )));
        }

        let images = config.images.take().map(ImageRules::new).transpose()?;

        Ok(Self {
            config,
            files: files.map(Arc::new),
            images: images.map(Arc::new),
        })
    }
}

impl ImageRules {
    fn new(images: config::Images) -> Result<Self> {
        let variants = images
            .variants
            .iter()
            .map(|(name, variant)| match is_name(name) {
                true => Ok((name.clone(), Arc::new(Choices::new(name, variant)?))),
                false => Err(Error::InvalidConfig(format!(
                    "invalid name of a variant {name:?}"
                ))),
            })
            .collect::<Result<_>>()?;
        Ok(Self {
            max_size: images.max_size,
            max_pixels: images.max_pixels,
            variants,
        })
    }

    /// `None` if the config has no such variant.
    fn open(&self, name: &str, accepted: &[OutputFormat]) -> Option<Content> {
        if let Some(choices) = Choices::described_by(name, &self.variants) {
            return Some(Content::TilesInfo(choices));
        }
        Some(Content::Variant {
            wanted: Wanted::new(name, &self.variants, accepted)?,
            max_pixels: self.max_pixels,
        })
    }
}

fn unauthorized(reason: moxyd_auth::Error) -> Error {
    Error::Unauthorized(Some(reason))
}

/// Returns when the object expires. The time comes from its id, so a changed TTL
/// applies to old objects too.
fn check_ttl(object: &ObjectId, access: &Access, now: SystemTime) -> Result<Option<SystemTime>> {
    // Not only for the time: the storage would report an invalid id as its own
    // failure.
    let created = created_at(object.id)
        .filter(|_| object.validate().is_ok())
        .ok_or(Error::NotFound)?;
    // Out of range means never.
    let expires_at = access.ttl.and_then(|ttl| created.checked_add(ttl));
    match expires_at {
        Some(expires_at) if now >= expires_at => Err(Error::NotFound),
        expires_at => Ok(expires_at),
    }
}

fn created_at(id: Uuid) -> Option<SystemTime> {
    let (secs, nanos) = id.get_timestamp()?.to_unix();
    UNIX_EPOCH.checked_add(Duration::new(secs, nanos))
}
