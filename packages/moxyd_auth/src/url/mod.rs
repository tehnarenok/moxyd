//! Object URLs, and what is signed of them.

mod signed;

use moxyd_types::{InvalidField, MediaType, ORIG_NAME, ObjectId, Tenant, is_name, is_url_variant};
use uuid::Uuid;

pub(crate) use signed::SignedParams;

use crate::{
    access::{Scope, Target, TargetTenant, media_name, parse_media},
    error::{Error, Result},
};

const TEMPLATE: &str = "{variant}";
/// Stands for all variants in a signed path. Cannot occur in a real one.
const ALL_VARIANTS: &str = "*";

/// Buckets and their `public_url`, the same values as in the config of moxyd.
#[derive(Clone, Debug)]
pub struct Urls {
    /// The longest `public_url` first.
    buckets: Vec<Bucket>,
}

#[derive(Clone, Debug)]
struct Bucket {
    name: String,
    public_url: String,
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
/// moxyd. The proxy parses requests into it, after removing the prefix, and uses
/// only this for tokens, signatures and storage.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct ObjectPath {
    pub object: ObjectId,
    pub name: UrlName,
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
    /// Takes pairs of a bucket and its `public_url`. As in the config of moxyd,
    /// this can also be only a path, if moxyd has no `public_url`.
    pub fn new(buckets: &[(&str, &str)]) -> Result<Self> {
        let mut checked: Vec<Bucket> = Vec::with_capacity(buckets.len());

        for &(name, public_url) in buckets {
            // The URL is not quoted, it could contain a password.
            let fail = |reason| {
                Err(Error::InvalidConfig(format!(
                    "`public_url` of bucket {name:?}: {reason}"
                )))
            };

            if !is_name(name) {
                return fail("invalid bucket name");
            }
            if !is_public_url(public_url) {
                return fail("not an http(s) URL, or it has a trailing slash, query or fragment");
            }
            if checked.iter().any(|bucket| bucket.name == name) {
                return fail("the bucket is repeated");
            }
            if checked.iter().any(|bucket| bucket.public_url == public_url) {
                return fail("another bucket has the same URL");
            }
            checked.push(Bucket {
                name: name.into(),
                public_url: public_url.into(),
            });
        }

        checked.sort_by_key(|bucket| std::cmp::Reverse(bucket.public_url.len()));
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
        let bucket = self
            .buckets
            .iter()
            .find(|bucket| bucket.name == object.bucket)
            .ok_or(Error::InvalidRequest("unknown bucket"))?;

        let url = format!(
            "{}{}",
            bucket.public_url,
            path.after_bucket(path.name.as_str())
        );
        // For example `/media` with the tenant `a`, and `/media/a`.
        if self.locate(&url).map(|(found, _)| &found.name) != Some(&bucket.name) {
            return Err(Error::InvalidRequest(
                "the `public_url` of another bucket hides this object",
            ));
        }

        Ok(ObjectUrl { url, path })
    }

    /// The bucket, and the rest of the URL after the slash.
    fn locate<'a>(&self, url: &'a str) -> Option<(&Bucket, &'a str)> {
        self.buckets.iter().find_map(|bucket| {
            let rest = url.strip_prefix(&bucket.public_url)?.strip_prefix('/')?;
            Some((bucket, rest))
        })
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

    /// For tokens, which name only a bucket and a tenant.
    pub fn target(&self) -> Target<'_> {
        Target {
            bucket: &self.object.bucket,
            tenant: self.object.tenant.as_ref().map(|tenant| TargetTenant {
                name: &tenant.name,
                value: tenant.value.as_deref(),
            }),
        }
    }

    /// The fields are public, so a path is not always the result of `parse`.
    pub(crate) fn validate(&self) -> Result<()> {
        self.object.validate().map_err(|field| {
            Error::InvalidRequest(match field {
                InvalidField::Bucket => "invalid bucket name",
                InvalidField::TenantName => "invalid tenant name",
                InvalidField::TenantValue => "invalid tenant value",
                InvalidField::Id => "the id is not a UUIDv7",
            })
        })?;
        self.name.validate(self.object.media)
    }

    /// The text that is signed, the same for both sides.
    pub(crate) fn canonical(&self, all_variants: bool, key: &str, iat: &str, exp: &str) -> String {
        let name = match all_variants {
            true => ALL_VARIANTS,
            false => self.name.as_str(),
        };
        let (bucket, path) = (&self.object.bucket, self.after_bucket(name));
        format!("moxyd/v1/url\n/{bucket}{path}\n{key}\n{iat}\n{exp}")
    }

    /// `[/<tenant>[/<value>]]/<type>/<id>/<name>`
    fn after_bucket(&self, name: &str) -> String {
        let object = &self.object;
        let mut path = String::new();
        let mut push = |segment: &str| {
            path.push('/');
            path.push_str(segment);
        };

        if let Some(tenant) = &object.tenant {
            push(&tenant.name);
            if let Some(value) = &tenant.value {
                push(value);
            }
        }
        push(media_name(object.media));
        push(&object.id.hyphenated().to_string());
        push(name);
        path
    }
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

/// The only parser, for requests and for `Urls`. `path` is what follows the
/// bucket and a slash.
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
    let tenant = segments.next().map(|scope| match scope.split_once('/') {
        Some((name, value)) => Tenant {
            name: name.into(),
            value: Some(value.into()),
        },
        None => Tenant {
            name: scope.into(),
            value: None,
        },
    });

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

/// Only the usual form, so that an object has one address.
fn parse_id(text: &str) -> Option<Uuid> {
    Uuid::try_parse(text)
        .ok()
        .filter(|id| id.hyphenated().to_string() == text)
}

/// `http(s)://host[:port][/path]`, or only `/path`.
fn is_public_url(url: &str) -> bool {
    let rest = match url
        .strip_prefix("https://")
        .or_else(|| url.strip_prefix("http://"))
    {
        Some(rest) => rest,
        None => return is_path(url),
    };

    let (authority, path) = match rest.find('/') {
        Some(slash) => rest.split_at(slash),
        None => (rest, ""),
    };
    // No `@`: credentials do not belong into a public URL.
    let authority_is_valid = authority.starts_with(|c: char| c.is_ascii_alphanumeric() || c == '[')
        && authority.bytes().all(
            |b| matches!(b, b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'.' | b'-' | b'_' | b':' | b'[' | b']'),
        );
    authority_is_valid && (path.is_empty() || is_path(path))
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
