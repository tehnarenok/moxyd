//! Where an object is, and its URLs.

use std::{
    fmt,
    time::{Duration, SystemTime},
};

use moxyd_auth::{ObjectUrl, Op, UrlName};
use moxyd_types::{MediaType, ObjectId, UrlVariant};
#[cfg(feature = "client")]
use reqwest::Method;
#[cfg(feature = "client")]
use tracing::Instrument;
use uuid::Uuid;

#[cfg(feature = "client")]
use crate::trace::Call;
use crate::{
    Area,
    error::{Error, Result},
};

/// Signed URLs are rounded, so that browsers can cache them. They live up to this
/// much longer than asked, and moxyd counts it too.
const URL_STEP: u64 = 3600;

/// Says where an object is, not that it exists. Its id is all that a backend has
/// to store.
#[derive(Clone)]
pub struct Object {
    pub(crate) area: Area,
    pub(crate) object: ObjectId,
}

/// For clients, without a signature. See [`signed`](Self::signed).
#[derive(Clone)]
pub struct Url {
    area: Area,
    url: ObjectUrl,
}

impl Object {
    pub(crate) fn new(area: Area, object: ObjectId) -> Self {
        Self { area, object }
    }

    pub fn id(&self) -> Uuid {
        self.object.id
    }

    pub fn media(&self) -> MediaType {
        self.object.media
    }

    /// With `{variant}`, which the page replaces with a name such as `small`.
    pub fn template(&self) -> Result<Url> {
        self.variants()?;
        self.url(UrlName::Template)
    }

    /// `small`, or `small.webp` for one format. Without it, moxyd chooses one that
    /// the browser supports. `zoom@2_1_0.webp` is one tile. A viewer needs all of
    /// them, so give it a signed [`template`](Self::template).
    pub fn variant(&self, name: &str) -> Result<Url> {
        let variants = self.variants()?;
        let exists = UrlVariant::parse(name).is_some_and(|wanted| {
            let formats = variants.get(wanted.name);
            formats.is_some_and(|formats| {
                let is_known = |format| formats.iter().any(|known| known == format);
                wanted.format.is_none_or(is_known)
            })
        });
        match exists {
            true => self.url(UrlName::Variant(name.into())),
            false => Err(self.unknown(&format!("there is no variant `{name}`"))),
        }
    }

    /// `zoom.json`: what a viewer needs to know about the tiles of `zoom`. The
    /// config of the SDK does not say which variants have tiles. For others, the
    /// URL is 404.
    pub fn tiles_info(&self, name: &str) -> Result<Url> {
        match self.variants()?.contains_key(name) {
            true => self.url(UrlName::Variant(format!("{name}.json"))),
            false => Err(self.unknown(&format!("there is no variant `{name}`"))),
        }
    }

    /// The file as it was uploaded.
    pub fn orig(&self) -> Result<Url> {
        if self.object.media == MediaType::Images && !self.area.place().serve_orig {
            return Err(self.unknown("original images are not served here"));
        }
        self.url(UrlName::Orig)
    }

    /// Asks moxyd. An expired object does not exist.
    #[cfg(feature = "client")]
    pub async fn exists(&self) -> Result<bool> {
        let place = self.area.place();
        if !crate::request::may_ask(place) {
            return Err(Error::NotAllowed {
                op: Op::Read,
                place: self.area.to_string(),
            });
        }
        let mut call = Call::start("exists", &Method::HEAD, Some(&self.area));
        call.set_object(&self.object);
        let exists = self.area.moxyd.exists(&self.object, place);
        let result = exists.instrument(call.span()).await;
        call.finish(result.as_ref().map(|exists| match exists {
            true => "exists",
            false => "missing",
        }));
        result
    }

    fn variants(&self) -> Result<&std::collections::BTreeMap<String, Vec<String>>> {
        match (&self.area.bucket_config().images, self.object.media) {
            (Some(images), MediaType::Images) => Ok(&images.variants),
            _ => Err(self.unknown("files have no variants")),
        }
    }

    fn url(&self, name: UrlName) -> Result<Url> {
        Ok(Url {
            url: self.area.moxyd.urls.build(&self.object, name)?,
            area: self.area.clone(),
        })
    }

    fn unknown(&self, reason: &str) -> Error {
        Error::UnknownPlace(format!("`{}`: {reason}", self.area))
    }
}

impl Url {
    pub fn as_str(&self) -> &str {
        self.url.as_str()
    }

    /// Whoever has the result can read this, without a cookie. Repeated calls
    /// return the same URL for an hour, and it can live up to an hour longer than
    /// `lifetime`.
    ///
    /// In a public place, this is the URL without a signature: it needs none.
    pub fn signed(&self, lifetime: Duration) -> Result<String> {
        if self.area.place().public {
            return Ok(self.as_str().into());
        }
        self.area.check_op(Op::ReadUrl)?;
        let moxyd = &self.area.moxyd;
        let max = moxyd.config.max_lifetime.read_url;
        crate::area::check_lifetime(lifetime, max.map(|max| max.saturating_sub(URL_STEP)))?;
        Ok(moxyd
            .signer
            .sign_url(&self.url, lifetime, SystemTime::now())?)
    }
}

impl fmt::Display for Url {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl fmt::Debug for Url {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Url({self})")
    }
}

impl PartialEq for Object {
    fn eq(&self, other: &Self) -> bool {
        self.object == other.object
    }
}

impl Eq for Object {}

impl fmt::Debug for Object {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Object({} in {})", self.object.id, self.area)
    }
}
