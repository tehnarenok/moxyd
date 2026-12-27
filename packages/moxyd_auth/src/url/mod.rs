//! Object URLs, and what is signed of them.

mod signed;

use moxyd_types::{InvalidField, MediaType, ORIG_NAME, ObjectId, Tenant, is_name, is_url_variant};
use uuid::Uuid;

pub(crate) use signed::{Form, SignedParams};

use crate::{
    access::{Scope, Target, media_name, parse_media},
    error::{Error, Result},
};

/// First segment of every path of objects in moxyd. The proxy uses it too.
pub const ROOT: &str = "moxyd";
const TEMPLATE: &str = "{variant}";
/// In place of a name in a signed text. Neither is a valid name.
const ALL_VARIANTS: &str = "*";
const EXISTS: &str = "?";
/// A valid id where none is needed.
const ANY_ID: Uuid = Uuid::from_u128(0x7000_8000_0000_0000_0000);

/// How clients reach moxyd: `<base>/moxyd/<bucket>/…`, or without `/moxyd`.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct PublicUrl {
    /// A full `http(s)` URL without a trailing slash. Can have a path.
    pub base: String,
    /// `false` if a reverse proxy adds `/moxyd`.
    #[cfg_attr(feature = "serde", serde(default = "with_moxyd"))]
    pub with_moxyd: bool,
}

#[cfg(feature = "serde")]
fn with_moxyd() -> bool {
    true
}

/// Buckets and their `public_url`, the same values as in the config of moxyd.
#[derive(Clone, Debug)]
pub struct Urls {
    buckets: Vec<Bucket>,
}

#[derive(Clone, Debug)]
struct Bucket {
    name: String,
    /// Of all its URLs, up to the slash after its name. Never the start of the
    /// one of another bucket, so a URL belongs to at most one.
    start: String,
}

/// The last segment of a URL. `Template` and `Variant` exist only for images.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum UrlName {
    /// `{variant}`, to be replaced by the client.
    Template,
    /// `small` or `small.webp`.
    Variant(String),
    Orig,
}

/// `/<bucket>/<scope>/<type>/<id>/<name>`, the part of a URL that belongs to
/// moxyd. The proxy parses requests into it, after removing `/moxyd`, and uses
/// only this for tokens, signatures and storage.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct ObjectPath {
    pub object: ObjectId,
    pub name: UrlName,
}

/// `/<bucket>/<scope>/<type>`, where uploads go. Used like [`ObjectPath`].
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct UploadPath {
    pub bucket: String,
    pub tenant: Option<Tenant>,
    pub media: MediaType,
}

/// A checked URL of one object, or a template for its variants. It says where
/// the URL points, not that the object exists.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct ObjectUrl {
    url: String,
    path: ObjectPath,
}

/// What a URL must point to. Fields that are `None` are not checked.
///
/// **Always set `scope` for input from a user**, otherwise the URL of another
/// user is accepted.
#[derive(Clone, Copy, Debug, Default)]
pub struct Expected<'a> {
    pub bucket: Option<&'a str>,
    /// Tenant and its value.
    pub scope: Option<&'a Scope>,
    pub media: Option<MediaType>,
    pub template: Option<bool>,
}

impl Urls {
    /// Takes pairs of a bucket and its `public_url`. Several can have the same
    /// one.
    pub fn new(buckets: &[(&str, &PublicUrl)]) -> Result<Self> {
        let mut checked: Vec<Bucket> = Vec::with_capacity(buckets.len());

        for &(name, public_url) in buckets {
            // The URL is not quoted, it could contain a password.
            let fail = |reason: &str| {
                Err(Error::InvalidConfig(format!(
                    "`public_url` of bucket {name:?}: {reason}"
                )))
            };

            if !is_name(name) {
                return fail("invalid bucket name");
            }
            if let Err(reason) = check_base(&public_url.base) {
                return fail(reason);
            }
            if checked.iter().any(|bucket| bucket.name == name) {
                return fail("the bucket is repeated");
            }
            let start = public_url.start(name);
            // Otherwise a URL could be one of an object in both.
            if let Some(other) = checked
                .iter()
                .find(|other| start.starts_with(&other.start) || other.start.starts_with(&start))
            {
                return fail(&format!(
                    "its URLs overlap with those of bucket `{}`",
                    other.name
                ));
            }
            checked.push(Bucket {
                name: name.into(),
                start,
            });
        }

        Ok(Self { buckets: checked })
    }

    /// Accepts a template or a URL of one object, without a signature.
    /// `NotMoxyd` if it is anything else.
    pub fn parse(&self, url: &str) -> Result<ObjectUrl> {
        let (bucket, path) = self.locate(url).ok_or(Error::NotMoxyd)?;
        let path = parse_path(&bucket.name, path).ok_or(Error::NotMoxyd)?;

        Ok(ObjectUrl {
            url: url.into(),
            path,
        })
    }

    /// Builds the URL from an id, without asking anyone.
    pub fn build(&self, object: &ObjectId, name: UrlName) -> Result<ObjectUrl> {
        let path = ObjectPath {
            object: object.clone(),
            name,
        };
        path.validate()?;
        let url = self.join(&object.bucket, &path.after_bucket(path.name.as_str()))?;

        Ok(ObjectUrl { url, path })
    }

    /// Where to send an upload. Without a token.
    pub fn build_upload(&self, path: &UploadPath) -> Result<String> {
        path.validate()?;
        self.join(&path.bucket, &path.after_bucket())
    }

    /// The URL of an object without a name, which only tells whether it exists.
    pub fn build_unnamed(&self, object: &ObjectId) -> Result<String> {
        validate_object(object)?;
        self.join(&object.bucket, &unnamed_after_bucket(object))
    }

    /// `path` starts with a slash.
    fn join(&self, bucket: &str, path: &str) -> Result<String> {
        let bucket = self
            .buckets
            .iter()
            .find(|known| known.name == bucket)
            .ok_or(Error::InvalidRequest("unknown bucket"))?;
        Ok(format!(
            "{}{}",
            bucket.start,
            path.strip_prefix('/').unwrap_or(path)
        ))
    }

    /// The bucket, and the rest of the URL after the slash.
    fn locate<'a>(&self, url: &'a str) -> Option<(&Bucket, &'a str)> {
        self.buckets
            .iter()
            .find_map(|bucket| Some((bucket, url.strip_prefix(&bucket.start)?)))
    }
}

impl PublicUrl {
    /// The only place that applies `with_moxyd`.
    fn start(&self, bucket: &str) -> String {
        let base = &self.base;
        match self.with_moxyd {
            true => format!("{base}/{ROOT}/{bucket}/"),
            false => format!("{base}/{bucket}/"),
        }
    }
}

impl ObjectUrl {
    pub fn object(&self) -> &ObjectId {
        &self.path.object
    }

    pub fn name(&self) -> &UrlName {
        &self.path.name
    }

    pub fn as_str(&self) -> &str {
        &self.url
    }

    /// Every field that is set must match, otherwise `Mismatch`.
    pub fn expect(&self, expected: &Expected) -> Result<()> {
        let target = self.path.target();
        let check = |field, matches| match matches {
            true => Ok(()),
            false => Err(Error::Mismatch { field }),
        };

        check(
            "bucket",
            expected.bucket.is_none_or(|bucket| bucket == target.bucket),
        )?;
        check(
            "scope",
            expected
                .scope
                .is_none_or(|scope| scope.covers(target.tenant)),
        )?;
        check(
            "type",
            expected
                .media
                .is_none_or(|media| media == self.path.object.media),
        )?;
        check(
            "form",
            expected
                .template
                .is_none_or(|template| template == self.is_template()),
        )
    }

    pub(crate) fn is_template(&self) -> bool {
        self.path.name == UrlName::Template
    }

    pub(crate) fn path(&self) -> &ObjectPath {
        &self.path
    }
}

impl ObjectPath {
    /// `NotMoxyd` if it is not the path of an object. This includes a template:
    /// a request always has a real name.
    pub fn parse(path: &str) -> Result<Self> {
        path.strip_prefix('/')
            .and_then(|path| path.split_once('/'))
            .and_then(|(bucket, path)| parse_path(bucket, path))
            .filter(|path| path.name != UrlName::Template)
            .ok_or(Error::NotMoxyd)
    }

    /// `/<bucket>/<scope>/<type>/<id>`, an object without a name.
    pub fn parse_unnamed(path: &str) -> Result<ObjectId> {
        path.rsplit_once('/')
            .and_then(|(path, id)| Some((parse_upload(path)?, parse_id(id)?)))
            .map(|(path, id)| ObjectId {
                bucket: path.bucket,
                tenant: path.tenant,
                media: path.media,
                id,
            })
            .filter(|object| object.validate().is_ok())
            .ok_or(Error::NotMoxyd)
    }

    /// For tokens, which name only a bucket and a tenant.
    pub fn target(&self) -> Target<'_> {
        Target::new(&self.object.bucket, self.object.tenant.as_ref())
    }

    /// Line 7 of the signed text.
    pub(crate) fn signed_name(&self, all_variants: bool) -> &str {
        match all_variants {
            true => ALL_VARIANTS,
            false => self.name.as_str(),
        }
    }

    /// The fields are public, so a path is not always the result of `parse`.
    pub(crate) fn validate(&self) -> Result<()> {
        validate_object(&self.object)?;
        self.name.validate(self.object.media)
    }

    /// `[/<tenant>[/<value>]]/<type>/<id>/<name>`
    fn after_bucket(&self, name: &str) -> String {
        format!("{}/{name}", unnamed_after_bucket(&self.object))
    }
}

impl UploadPath {
    /// `NotMoxyd` if it is not a path for uploads.
    pub fn parse(path: &str) -> Result<Self> {
        parse_upload(path).ok_or(Error::NotMoxyd)
    }

    /// For tokens, which name only a bucket and a tenant.
    pub fn target(&self) -> Target<'_> {
        Target::new(&self.bucket, self.tenant.as_ref())
    }

    fn validate(&self) -> Result<()> {
        // The rules of an object, with an id that is always valid.
        validate_object(&ObjectId {
            bucket: self.bucket.clone(),
            tenant: self.tenant.clone(),
            media: self.media,
            id: ANY_ID,
        })
    }

    /// `[/<tenant>[/<value>]]/<type>`
    fn after_bucket(&self) -> String {
        area_after_bucket(self.tenant.as_ref(), self.media)
    }
}

/// `[/<tenant>[/<value>]]/<type>`
fn area_after_bucket(tenant: Option<&Tenant>, media: MediaType) -> String {
    let mut path = String::new();
    let value = tenant.and_then(|tenant| tenant.value.as_deref());
    let segments = [tenant.map(|tenant| tenant.name.as_str()), value];
    for segment in segments.into_iter().flatten().chain([media_name(media)]) {
        path.push('/');
        path.push_str(segment);
    }
    path
}

/// `[/<tenant>[/<value>]]/<type>/<id>`
fn unnamed_after_bucket(object: &ObjectId) -> String {
    let area = area_after_bucket(object.tenant.as_ref(), object.media);
    format!("{area}/{}", object.id.hyphenated())
}

/// The text that is signed, the same for both sides: one field per line, always
/// in this order. It is a protocol of its own and does not follow the URL, so a
/// new structure of URLs does not change any signature.
///
/// Unambiguous only for a valid object and name, which have no line breaks.
pub(crate) fn signed_text(
    object: &ObjectId,
    name: &str,
    key: &str,
    iat: &str,
    exp: &str,
) -> String {
    let tenant = object.tenant.as_ref();
    [
        "moxyd/v1/url",
        &object.bucket,
        // Never empty if there is one.
        tenant.map_or("", |tenant| &tenant.name),
        tenant
            .and_then(|tenant| tenant.value.as_deref())
            .unwrap_or_default(),
        media_name(object.media),
        &object.id.hyphenated().to_string(),
        name,
        key,
        iat,
        exp,
    ]
    .join("\n")
}

/// The signed text of a question whether the object exists.
pub(crate) fn signed_exists(object: &ObjectId, key: &str, iat: &str, exp: &str) -> String {
    signed_text(object, EXISTS, key, iat, exp)
}

pub(crate) fn validate_object(object: &ObjectId) -> Result<()> {
    object.validate().map_err(|field| {
        Error::InvalidRequest(match field {
            InvalidField::Bucket => "invalid bucket name",
            InvalidField::TenantName => "invalid tenant name",
            InvalidField::TenantValue => "invalid tenant value",
            InvalidField::Id => "the id is not a UUIDv7",
        })
    })
}

impl UrlName {
    fn as_str(&self) -> &str {
        match self {
            Self::Template => TEMPLATE,
            Self::Variant(name) => name,
            Self::Orig => ORIG_NAME,
        }
    }

    fn validate(&self, media: MediaType) -> Result<()> {
        match self {
            Self::Orig => Ok(()),
            _ if media == MediaType::Files => Err(Error::InvalidRequest("files have no variants")),
            Self::Variant(name) if !is_url_variant(name) => {
                Err(Error::InvalidRequest("invalid variant name"))
            }
            _ => Ok(()),
        }
    }
}

/// The parser of objects with a name, for requests and for `Urls`. `path` is
/// what follows the bucket and a slash.
fn parse_path(bucket: &str, path: &str) -> Option<ObjectPath> {
    // From the end, because a tenant can be called `images`.
    let mut segments = path.rsplitn(4, '/');
    let name = match segments.next()? {
        TEMPLATE => UrlName::Template,
        ORIG_NAME => UrlName::Orig,
        name => UrlName::Variant(name.into()),
    };
    let id = parse_id(segments.next()?)?;
    let media = parse_media(segments.next()?)?;
    let tenant = segments.next().map(parse_scope);

    let path = ObjectPath {
        object: ObjectId {
            bucket: bucket.into(),
            tenant,
            media,
            id,
        },
        name,
    };
    // Also rejects slashes left in the value.
    path.validate().ok()?;
    Some(path)
}

/// `/<bucket>/<scope>/<type>`
fn parse_upload(path: &str) -> Option<UploadPath> {
    let (bucket, path) = path.strip_prefix('/')?.split_once('/')?;
    // From the end, like above.
    let mut segments = path.rsplitn(2, '/');
    let path = UploadPath {
        bucket: bucket.into(),
        media: parse_media(segments.next()?)?,
        tenant: segments.next().map(parse_scope),
    };
    path.validate().ok()?;
    Some(path)
}

/// Names still have to be validated.
fn parse_scope(scope: &str) -> Tenant {
    match scope.split_once('/') {
        Some((name, value)) => Tenant {
            name: name.into(),
            value: Some(value.into()),
        },
        None => Tenant {
            name: scope.into(),
            value: None,
        },
    }
}

/// Only the usual form, so that an object has one address.
fn parse_id(text: &str) -> Option<Uuid> {
    Uuid::try_parse(text)
        .ok()
        .filter(|id| id.hyphenated().to_string() == text)
}

/// `http(s)://host[:port][/path]`. The reason never quotes it.
fn check_base(url: &str) -> Result<(), &'static str> {
    const FORM: &str = "not a full http(s) URL, or it has a trailing slash, query or fragment";

    let rest = url
        .strip_prefix("https://")
        .or_else(|| url.strip_prefix("http://"))
        .ok_or(FORM)?;
    let (authority, path) = match rest.find('/') {
        Some(slash) => rest.split_at(slash),
        None => (rest, ""),
    };
    // No `@`: credentials do not belong into a public URL.
    let authority_is_valid = authority.starts_with(|c: char| c.is_ascii_alphanumeric() || c == '[')
        && authority.bytes().all(
            |b| matches!(b, b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'.' | b'-' | b'_' | b':' | b'[' | b']'),
        );
    if !authority_is_valid || !(path.is_empty() || is_path(path)) {
        return Err(FORM);
    }
    // Most likely a mistake: it would be there twice.
    match path.split('/').any(|segment| segment == ROOT) {
        true => Err("`base` must not contain `/moxyd`, that is what `with_moxyd` is for"),
        false => Ok(()),
    }
}

/// Starts with a slash and does not end with one. Only unreserved characters,
/// no empty, `.` or `..` segments.
fn is_path(path: &str) -> bool {
    path.strip_prefix('/').is_some_and(|path| {
        path.split('/').all(|segment| {
            !matches!(segment, "" | "." | "..")
                && segment.bytes().all(|b| {
                    matches!(b, b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'.' | b'_' | b'~' | b'-')
                })
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Written out, because the text is a part of the protocol.
    #[test]
    fn text_of_every_form() {
        let path = |tenant: Option<(&str, Option<&str>)>, media, name| ObjectPath {
            object: ObjectId {
                bucket: "my-bucket".into(),
                tenant: tenant.map(|(name, value)| Tenant {
                    name: name.into(),
                    value: value.map(Into::into),
                }),
                media,
                id: "01a2a995-da60-7000-8000-000000000001".parse().unwrap(),
            },
            name,
        };
        let small = || UrlName::Variant("small.webp".into());
        let user = path(Some(("users", Some("123"))), MediaType::Images, small());
        let public = path(Some(("public", None)), MediaType::Images, small());
        let file = path(None, MediaType::Files, UrlName::Orig);

        for (path, all_variants, expected) in [
            (
                &user,
                false,
                "moxyd/v1/url\nmy-bucket\nusers\n123\nimages\n\
                 01a2a995-da60-7000-8000-000000000001\nsmall.webp\nkey-1\n10\n20",
            ),
            (
                &user,
                true,
                "moxyd/v1/url\nmy-bucket\nusers\n123\nimages\n\
                 01a2a995-da60-7000-8000-000000000001\n*\nkey-1\n10\n20",
            ),
            (
                &public,
                false,
                "moxyd/v1/url\nmy-bucket\npublic\n\nimages\n\
                 01a2a995-da60-7000-8000-000000000001\nsmall.webp\nkey-1\n10\n20",
            ),
            (
                &file,
                false,
                "moxyd/v1/url\nmy-bucket\n\n\nfiles\n\
                 01a2a995-da60-7000-8000-000000000001\n_orig\nkey-1\n10\n20",
            ),
        ] {
            let name = path.signed_name(all_variants);
            let text = signed_text(&path.object, name, "key-1", "10", "20");
            assert_eq!(text, expected);
            assert_eq!(text.split('\n').count(), 10);
        }
        assert_eq!(
            signed_exists(&user.object, "key-1", "10", "20"),
            "moxyd/v1/url\nmy-bucket\nusers\n123\nimages\n\
             01a2a995-da60-7000-8000-000000000001\n?\nkey-1\n10\n20"
        );
    }
}
