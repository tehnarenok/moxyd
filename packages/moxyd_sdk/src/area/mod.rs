//! Places, and what a backend may do there.

use std::{
    fmt,
    sync::Arc,
    time::{Duration, SystemTime},
};

use moxyd_auth::{Expected, Grant, Op, Param, Scope, Upload as Permission, UploadPath};
use moxyd_types::{MediaType, ObjectId, Tenant, is_value};
use uuid::Uuid;

use crate::{
    Inner, Object,
    config::{self, Place},
    error::{Error, Result},
};

#[derive(Clone)]
pub struct Bucket {
    moxyd: Arc<Inner>,
    name: String,
}

/// One place: a bucket, and maybe a tenant with a value.
#[derive(Clone)]
pub struct Area {
    pub(crate) moxyd: Arc<Inner>,
    pub(crate) bucket: String,
    pub(crate) tenant: Option<Tenant>,
}

/// One place, or several at once. Only for reading.
#[derive(Clone)]
pub struct ReadArea {
    pub(crate) moxyd: Arc<Inner>,
    pub(crate) grant: Grant,
}

impl Bucket {
    pub(crate) fn new(moxyd: Arc<Inner>, name: &str) -> Self {
        Self {
            moxyd,
            name: name.into(),
        }
    }

    /// Objects without a tenant.
    pub fn no_tenant(&self) -> Result<Area> {
        if self.config().no_tenant.is_none() {
            return Err(self.unknown("there are no objects without a tenant for this backend"));
        }
        Ok(self.area(None))
    }

    /// A tenant without values.
    pub fn tenant(&self, name: &str) -> Result<Area> {
        if self.find(name)?.parameter.is_some() {
            return Err(self.unknown(&format!(
                "the tenant `{name}` needs a value, use `tenant_value`"
            )));
        }
        Ok(self.area(Some(Tenant {
            name: name.into(),
            value: None,
        })))
    }

    /// One value of a tenant, for example of one user. **It must come from the
    /// session,** never from the request.
    pub fn tenant_value(&self, name: &str, value: &str) -> Result<Area> {
        self.find(name)?;
        let key = (self.name.clone(), name.to_owned());
        let Some(parameter) = self.moxyd.parameters.get(&key) else {
            return Err(self.unknown(&format!("the tenant `{name}` has no values")));
        };
        if !is_value(value) || !parameter.matches(value) {
            return Err(Error::InvalidValue {
                parameter: parameter.name().into(),
            });
        }
        Ok(self.area(Some(Tenant {
            name: name.into(),
            value: Some(value.into()),
        })))
    }

    /// Every value of a tenant, for example for support staff. Needs `any_param`
    /// in the rules of moxyd.
    pub fn whole_tenant(&self, name: &str) -> Result<ReadArea> {
        let scope = Scope::Tenant {
            name: name.into(),
            param: Param::Any,
        };
        self.whole_area(scope, [&self.find(name)?.place])
    }

    /// Everything in the bucket that this backend may read. Needs `any_param` in
    /// the rules of moxyd.
    pub fn whole(&self) -> Result<ReadArea> {
        let config = self.config();
        let tenants = config.tenants.values().map(|tenant| &tenant.place);
        self.whole_area(Scope::Any, config.no_tenant.iter().chain(tenants))
    }

    /// One of the places is enough.
    fn whole_area<'a>(
        &self,
        scope: Scope,
        places: impl IntoIterator<Item = &'a Place>,
    ) -> Result<ReadArea> {
        let grant = Grant {
            bucket: self.name.clone(),
            scope,
        };
        let is_allowed = |place: &Place| place.read_any && place.ops.contains(&Op::Read);
        match places.into_iter().any(is_allowed) {
            true => Ok(ReadArea {
                moxyd: self.moxyd.clone(),
                grant,
            }),
            false => Err(Error::NotAllowed {
                op: Op::Read,
                place: describe(&grant),
            }),
        }
    }

    fn area(&self, tenant: Option<Tenant>) -> Area {
        Area {
            moxyd: self.moxyd.clone(),
            bucket: self.name.clone(),
            tenant,
        }
    }

    /// Exists, because names of buckets are checked when they are chosen.
    fn config(&self) -> &config::Bucket {
        &self.moxyd.config.buckets[&self.name]
    }

    fn find(&self, tenant: &str) -> Result<&config::Tenant> {
        let found = self.config().tenants.get(tenant);
        found.ok_or_else(|| self.unknown(&format!("there is no tenant `{tenant}`")))
    }

    fn unknown(&self, reason: &str) -> Error {
        Error::UnknownPlace(format!("bucket `{}`: {reason}", self.name))
    }
}

impl Area {
    /// Complete URL for one upload, for a browser. If the same request is sent
    /// again, it gets the same answer and stores nothing. `max_size` in bytes can
    /// only lower the limit of moxyd.
    pub fn upload_url(
        &self,
        media: MediaType,
        max_size: Option<u64>,
        lifetime: Duration,
    ) -> Result<String> {
        let token = self.write_token(Op::Write, media, max_size, lifetime)?;
        self.with_token(media, &token)
    }

    /// Can be used for any number of uploads until it expires. For imports, needs
    /// `write_many`.
    pub fn reusable_upload_url(
        &self,
        media: MediaType,
        max_size: Option<u64>,
        lifetime: Duration,
    ) -> Result<String> {
        let token = self.write_token(Op::WriteMany, media, max_size, lifetime)?;
        self.with_token(media, &token)
    }

    /// Sends a file from the backend itself.
    #[cfg(feature = "client")]
    pub fn upload(&self, media: MediaType) -> crate::Upload {
        crate::Upload::new(self.clone(), media)
    }

    /// An id that a user sends is harmless here: the place comes from the
    /// backend, so the id of another place leads to nothing. `NotMoxyd` if it
    /// cannot be one of moxyd.
    pub fn object(&self, media: MediaType, id: Uuid) -> Result<Object> {
        self.check_media(media)?;
        let object = ObjectId {
            bucket: self.bucket.clone(),
            tenant: self.tenant.clone(),
            media,
            id,
        };
        match object.validate() {
            Ok(()) => Ok(Object::new(self.clone(), object)),
            Err(_) => Err(Error::NotMoxyd),
        }
    }

    /// The same from a URL or a template that somebody else has sent. A signed URL
    /// is refused, so that it is not stored by mistake.
    pub fn object_from_url(&self, url: &str, media: MediaType) -> Result<Object> {
        self.check_media(media)?;
        let url = self.moxyd.urls.parse(url)?;
        url.expect(&Expected {
            bucket: Some(&self.bucket),
            scope: Some(&self.scope()),
            media: Some(media),
            template: None,
        })?;
        Ok(Object::new(self.clone(), url.object().clone()))
    }

    pub(crate) fn write_token(
        &self,
        op: Op,
        media: MediaType,
        max_size: Option<u64>,
        lifetime: Duration,
    ) -> Result<String> {
        self.check_media(media)?;
        self.check_op(op)?;
        check_lifetime(lifetime, self.moxyd.config.max_lifetime.write)?;
        let permission = Permission {
            bucket: self.bucket.clone(),
            scope: self.scope(),
            media,
            max_size,
        };
        let (signer, now) = (&self.moxyd.signer, SystemTime::now());
        Ok(match op {
            Op::WriteMany => signer.reusable_write_token(&permission, lifetime, now),
            _ => signer.write_token(&permission, lifetime, now),
        }?)
    }

    fn with_token(&self, media: MediaType, token: &str) -> Result<String> {
        let url = self.moxyd.urls.build_upload(&self.upload_path(media))?;
        Ok(format!("{url}?token={token}"))
    }

    pub(crate) fn upload_path(&self, media: MediaType) -> UploadPath {
        UploadPath {
            bucket: self.bucket.clone(),
            tenant: self.tenant.clone(),
            media,
        }
    }

    pub(crate) fn bucket_config(&self) -> &config::Bucket {
        &self.moxyd.config.buckets[&self.bucket]
    }

    pub(crate) fn place(&self) -> &Place {
        let bucket = self.bucket_config();
        match &self.tenant {
            Some(tenant) => &bucket.tenants[&tenant.name].place,
            None => bucket.no_tenant.as_ref().expect("checked by `no_tenant`"),
        }
    }

    pub(crate) fn check_op(&self, op: Op) -> Result<()> {
        match self.place().ops.contains(&op) {
            true => Ok(()),
            false => Err(Error::NotAllowed {
                op,
                place: self.to_string(),
            }),
        }
    }

    fn check_media(&self, media: MediaType) -> Result<()> {
        let bucket = self.bucket_config();
        let (enabled, name) = match media {
            MediaType::Files => (bucket.files.is_some(), "files"),
            MediaType::Images => (bucket.images.is_some(), "images"),
        };
        match enabled {
            true => Ok(()),
            false => Err(Error::UnknownPlace(format!(
                "bucket `{}`: `{name}` are not enabled",
                self.bucket
            ))),
        }
    }

    fn scope(&self) -> Scope {
        match &self.tenant {
            None => Scope::NoTenant,
            Some(tenant) => Scope::Tenant {
                name: tenant.name.clone(),
                param: tenant.value.clone().map_or(Param::None, Param::Exact),
            },
        }
    }

    fn grant(&self) -> Grant {
        Grant {
            bucket: self.bucket.clone(),
            scope: self.scope(),
        }
    }
}

impl ReadArea {
    /// `whole` and `whole_tenant` have already checked theirs.
    pub(crate) fn check(&self) -> Result<()> {
        let bucket = &self.moxyd.config.buckets[&self.grant.bucket];
        let place = match &self.grant.scope {
            Scope::NoTenant => bucket.no_tenant.as_ref(),
            Scope::Tenant { name, .. } => bucket.tenants.get(name).map(|tenant| &tenant.place),
            Scope::Any => return Ok(()),
        };
        match place.is_some_and(|place| place.ops.contains(&Op::Read)) {
            true => Ok(()),
            false => Err(Error::NotAllowed {
                op: Op::Read,
                place: self.to_string(),
            }),
        }
    }
}

/// `None`: only moxyd knows the limit.
pub(crate) fn check_lifetime(lifetime: Duration, max: Option<u64>) -> Result<()> {
    match max.map(Duration::from_secs) {
        // Tokens have whole seconds.
        Some(max) if lifetime.as_secs() > max.as_secs() => Err(Error::LifetimeTooLong { max }),
        _ => Ok(()),
    }
}

/// Like in a URL.
fn describe(Grant { bucket, scope }: &Grant) -> String {
    match scope {
        Scope::NoTenant => bucket.clone(),
        Scope::Any => format!("{bucket}/*"),
        Scope::Tenant { name, param } => match param {
            Param::None => format!("{bucket}/{name}"),
            Param::Exact(value) => format!("{bucket}/{name}/{value}"),
            Param::Any => format!("{bucket}/{name}/*"),
        },
    }
}

impl From<&Area> for ReadArea {
    fn from(area: &Area) -> Self {
        Self {
            moxyd: area.moxyd.clone(),
            grant: area.grant(),
        }
    }
}

impl From<Area> for ReadArea {
    fn from(area: Area) -> Self {
        Self::from(&area)
    }
}

impl From<&ReadArea> for ReadArea {
    fn from(area: &ReadArea) -> Self {
        area.clone()
    }
}

/// For logs, such as `my-bucket/users/123`.
impl fmt::Display for Area {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&describe(&self.grant()))
    }
}

impl fmt::Display for ReadArea {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&describe(&self.grant))
    }
}

impl fmt::Debug for Bucket {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Bucket({})", self.name)
    }
}

impl fmt::Debug for Area {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Area({self})")
    }
}

impl fmt::Debug for ReadArea {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "ReadArea({self})")
    }
}
