//! What the file looks like. An inherited field is an `Option`, which only
//! `resolve` fills in. Unknown fields are an error at every level.

mod limit;
mod variant;

use std::{
    collections::{BTreeMap, HashMap},
    fmt,
    net::SocketAddr,
    time::Duration,
};

use moxyd_auth::Issuers;
use moxyd_image::{Limits, Quality};
use moxyd_storage::{BackendConfig, EncryptionConfig};
use moxyd_types::units;
use serde::{
    Deserialize, Deserializer,
    de::{self, DeserializeOwned},
};
use serde_path_to_error::Segment;
use yaml_serde::Value;

pub use self::{
    limit::Limit,
    variant::{Mode, Source, Variant},
};
use crate::{
    error::{Problem, join},
    text::Expanded,
};

/// No value in them is ever quoted in a message.
const SECTIONS_WITH_SECRETS: [&str; 2] = ["encryption", "issuers"];
/// The same for these settings of a storage.
const STORAGE_SECRETS: [&str; 2] = ["access_key", "secret_key"];

/// In place of a value that is not quoted.
const HIDDEN: &str = "invalid value";
const NOT_BASE64: &str = "the key is not valid base64";
/// Starts of messages that do not end with what was expected, and what is shown
/// instead if the value is hidden. Never a part of the message: some quote it.
const REASONS: [(&str, &str); 6] = [
    ("encryption key is not valid base64", NOT_BASE64),
    (
        "invalid auth config: the key is not valid base64",
        NOT_BASE64,
    ),
    (
        "invalid auth config: the key is not 32 bytes",
        "the key is not 32 bytes",
    ),
    (
        "invalid image config: `background` must be ",
        "expected `#rrggbb` or `transparent`",
    ),
    (
        "invalid image config: `aspect` must look like ",
        "expected proportions such as `16:9`",
    ),
    (
        "invalid image config: a side of `aspect` must not be 0",
        "a side of `aspect` must not be 0",
    ),
];

/// Sorted, so that problems are always reported in the same order.
type Map<T> = BTreeMap<String, T>;

#[derive(Deserialize)]
#[serde(
    deny_unknown_fields,
    expecting = "settings such as `storages` and `buckets`"
)]
pub struct Config {
    #[serde(default)]
    pub server: Server,
    /// Read on its own, see `read`.
    #[serde(skip)]
    pub storages: HashMap<String, BackendConfig>,
    pub encryption: Option<EncryptionConfig>,
    #[serde(default)]
    pub issuers: Issuers,
    /// Names of issuers with `max_lifetime.delete`. An `Issuer` does not tell
    /// whether it was set.
    #[serde(skip)]
    pub delete_lifetimes: Vec<String>,
    #[serde(default)]
    pub image_processing: Limits,
    #[serde(default)]
    pub limits: CoreLimits,
    pub buckets: Map<Bucket>,
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields, expecting = "settings of the server")]
pub struct Server {
    #[serde(deserialize_with = "listen")]
    pub listen: Option<SocketAddr>,
    pub public_url: Option<PublicUrl>,
    pub cookie: Option<String>,
    pub cors: Option<Cors>,
    #[serde(deserialize_with = "units::optional_duration")]
    pub response_idle_timeout: Option<Duration>,
    #[serde(deserialize_with = "units::optional_duration")]
    pub shutdown_timeout: Option<Duration>,
}

#[derive(Deserialize)]
#[serde(
    deny_unknown_fields,
    expecting = "settings such as `base: https://media.example.com`"
)]
pub struct PublicUrl {
    pub base: String,
    /// The default belongs to the setting itself, it is not inherited.
    #[serde(default = "with_moxyd")]
    pub with_moxyd: bool,
}

fn with_moxyd() -> bool {
    true
}

#[derive(Default, Deserialize)]
#[serde(
    default,
    deny_unknown_fields,
    expecting = "settings such as `source_memory: 256MiB`"
)]
pub struct CoreLimits {
    #[serde(deserialize_with = "units::optional_size")]
    pub upload_memory: Option<u64>,
    #[serde(deserialize_with = "units::optional_size")]
    pub source_memory: Option<u64>,
    pub file_uploads: Option<usize>,
    #[serde(deserialize_with = "units::optional_duration")]
    pub variant_wait: Option<Duration>,
    pub max_waiting_variants: Option<usize>,
    #[serde(deserialize_with = "units::optional_duration")]
    pub upload_idle_timeout: Option<Duration>,
    #[serde(deserialize_with = "units::optional_duration")]
    pub image_upload_timeout: Option<Duration>,
    #[serde(deserialize_with = "units::optional_duration")]
    pub image_storage_timeout: Option<Duration>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, expecting = "settings such as `origins`")]
pub struct Cors {
    pub origins: Vec<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, expecting = "settings of a bucket")]
pub struct Bucket {
    pub storage: String,
    pub access: Option<Access>,
    pub public_url: Option<PublicUrl>,
    pub cdn: Option<Cdn>,
    #[serde(default, deserialize_with = "units::optional_duration")]
    pub max_age: Option<Duration>,
    pub cors: Option<Cors>,
    #[serde(default)]
    pub session: bool,
    pub ttl: Option<Ttl>,
    #[serde(default)]
    pub require_tenant: bool,
    #[serde(default)]
    pub encryption: bool,
    #[serde(default)]
    pub allow_plaintext: bool,
    pub files: Option<Files>,
    pub images: Option<Images>,
    #[serde(default)]
    pub tenants: Map<Tenant>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, expecting = "settings of files")]
pub struct Files {
    /// Required: a section that has no effect without it would be a trap.
    pub enabled: bool,
    #[serde(default, deserialize_with = "units::optional_size")]
    pub max_size: Option<u64>,
    pub allow: Option<Vec<String>>,
    pub unknown: Option<Unknown>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, expecting = "settings of images")]
pub struct Images {
    /// Required, like in `Files`.
    pub enabled: bool,
    #[serde(default, deserialize_with = "limit::size")]
    pub max_size: Option<Limit>,
    #[serde(default, deserialize_with = "limit::count")]
    pub max_pixels: Option<Limit>,
    pub serve_orig: Option<bool>,
    #[serde(default)]
    pub quality: Quality,
    #[serde(default)]
    pub variants: Map<Variant>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, expecting = "settings of a tenant")]
pub struct Tenant {
    pub parameter: Option<Parameter>,
    pub access: Option<Access>,
    pub cdn: Option<Cdn>,
    #[serde(default, deserialize_with = "units::optional_duration")]
    pub max_age: Option<Duration>,
    pub ttl: Option<Ttl>,
    pub images: Option<TenantImages>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, expecting = "settings such as `serve_orig: true`")]
pub struct TenantImages {
    pub serve_orig: Option<bool>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, expecting = "settings `name` and `pattern`")]
pub struct Parameter {
    pub name: String,
    pub pattern: String,
}

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Access {
    Private,
    Public,
}

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Cdn {
    None,
    Revalidate,
}

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Unknown {
    Deny,
    Allow,
}

/// The own message of `SocketAddr` does not say what an address looks like.
fn listen<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<SocketAddr>, D::Error> {
    struct Visitor;

    impl de::Visitor<'_> for Visitor {
        type Value = SocketAddr;

        fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
            f.write_str("an address such as `0.0.0.0:8080`")
        }

        fn visit_str<E: de::Error>(self, value: &str) -> Result<SocketAddr, E> {
            value
                .parse()
                .map_err(|_| E::invalid_value(de::Unexpected::Str(value), &self))
        }
    }

    deserializer.deserialize_str(Visitor).map(Some)
}

#[derive(Clone, Copy)]
pub enum Ttl {
    Never,
    After(Duration),
}

impl<'de> Deserialize<'de> for Ttl {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Visitor;

        impl de::Visitor<'_> for Visitor {
            type Value = Ttl;

            fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
                f.write_str("a duration such as `90d`, or `never`")
            }

            fn visit_str<E: de::Error>(self, value: &str) -> Result<Ttl, E> {
                if value == "never" {
                    return Ok(Ttl::Never);
                }
                units::parse_duration(value)
                    .map(Ttl::After)
                    .ok_or_else(|| E::invalid_value(de::Unexpected::Str(value), &self))
            }
        }

        deserializer.deserialize_str(Visitor)
    }
}

pub fn read(mut tree: Value, expanded: &Expanded) -> Result<Config, Problem> {
    let storages = match &mut tree {
        Value::Mapping(root) => root.remove("storages"),
        _ => None,
    };

    let delete_lifetimes = delete_lifetimes(&tree);

    let mut config: Config = typed(tree, "", expanded)?;
    config.delete_lifetimes = delete_lifetimes;
    config.storages = match storages {
        Some(storages) => read_storages(storages, expanded)?,
        None => return Err(Problem::new("", "missing field `storages`")),
    };
    Ok(config)
}

fn delete_lifetimes(tree: &Value) -> Vec<String> {
    let issuers = tree.get("issuers").and_then(Value::as_mapping);
    issuers
        .into_iter()
        .flatten()
        .filter(|(_, issuer)| {
            let lifetimes = issuer.get("max_lifetime");
            lifetimes.is_some_and(|lifetimes| lifetimes.get("delete").is_some())
        })
        .filter_map(|(name, _)| Some(name.as_str()?.to_owned()))
        .collect()
}

/// Not through `BackendConfig`: `serde` first copies an enum with a tag, and
/// then no longer knows the path of a wrong value. It could be a secret.
fn read_storages(
    value: Value,
    expanded: &Expanded,
) -> Result<HashMap<String, BackendConfig>, Problem> {
    #[derive(Deserialize)]
    #[serde(rename_all = "lowercase")]
    enum Type {
        S3,
        Fs,
    }

    typed::<Map<Value>>(value, "storages", expanded)?
        .into_iter()
        .map(|(name, mut value)| {
            let path = join("storages", &name);
            let tag = match &mut value {
                Value::Mapping(map) => map.remove("type"),
                _ => return Err(Problem::new(path, "must have settings such as `type`")),
            };
            let tag = tag.ok_or_else(|| Problem::new(&path, "missing field `type`"))?;

            let storage = match typed(tag, &join(&path, "type"), expanded)? {
                Type::S3 => BackendConfig::S3(typed(value, &path, expanded)?),
                Type::Fs => BackendConfig::Fs(typed(value, &path, expanded)?),
            };
            Ok((name, storage))
        })
        .collect()
}

/// `base` is the path of `value`.
fn typed<T: DeserializeOwned>(value: Value, base: &str, expanded: &Expanded) -> Result<T, Problem> {
    serde_path_to_error::deserialize(value).map_err(|err| {
        let path = match err.path().to_string() {
            path if path == "." => base.into(),
            path => join(base, &path),
        };
        let message = err.inner().to_string();
        let is_variable = expanded.contains(&path);
        let hide = is_variable || may_quote_secret(err.path(), &message);
        Problem::new(path, explain(&message, hide, is_variable))
    })
}

/// The message without names of Rust types, and without the value if `hide` is
/// set.
fn explain(message: &str, hide: bool, is_variable: bool) -> String {
    // Only these end with text from the code. Others can quote a value that
    // itself contains `, expected `.
    let has_expected = ["invalid type: ", "invalid value: ", "unknown variant "]
        .iter()
        .any(|start| message.starts_with(start));
    let parts = message.rsplit_once(", expected ").filter(|_| has_expected);

    let Some((found, expected)) = parts else {
        if !hide {
            return message.into();
        }
        return match REASONS.iter().find(|(start, _)| message.starts_with(start)) {
            Some((_, reason)) => format!("{HIDDEN}, {reason}"),
            None => HIDDEN.into(),
        };
    };

    let found = if hide { HIDDEN } else { found };
    let (expected, is_text) = match expected {
        // The only setting of this type is a quality.
        "u8" => ("a number from 1 to 100", false),
        "u32" => ("a whole number from 0 to 4294967295", false),
        // Nobody reaches the limit of these by mistake.
        "u64" | "usize" => ("a non-negative whole number", false),
        "a boolean" => ("a boolean", false),
        "a Value::Tagged enum" => ("a string", true),
        expected => (expected, true),
    };
    let hint = match is_variable && !is_text {
        true => ", but a variable is always text",
        false => "",
    };
    format!("{found}, expected {expected}{hint}")
}

/// Whether the message is about a value that is a secret, or could be one that
/// was written into the wrong setting.
fn may_quote_secret(path: &serde_path_to_error::Path, message: &str) -> bool {
    let is_in = |segment: Option<&Segment>, names: &[&str]| matches!(segment, Some(Segment::Map { key }) if names.contains(&key.as_str()));

    if is_in(path.iter().next_back(), &STORAGE_SECRETS) {
        return true;
    }
    // These two name only a field.
    is_in(path.iter().next(), &SECTIONS_WITH_SECRETS)
        && !message.starts_with("missing field")
        && !message.starts_with("unknown field")
}
