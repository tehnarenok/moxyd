//! What a backend may do, and what it has to know for it. Made by `moxyd config
//! sdk`. Has no secret. See `SPEC.md`, section 2.
//!
//! Only for better errors: if it is old, moxyd still decides correctly.

use std::collections::BTreeMap;

use moxyd_auth::{Op, PublicUrl};
use serde::{Deserialize, Deserializer, Serialize};

use crate::error::{Error, Result};

/// Raised only if an older SDK would misunderstand the file.
pub const VERSION: u32 = 1;

/// Unknown fields are ignored, so that an older SDK reads the file of a newer
/// moxyd.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Config {
    pub version: u32,
    /// Id of the key that belongs to the secret of the backend.
    pub key_id: String,
    /// Name of the cookie.
    pub cookie: String,
    #[serde(default)]
    pub max_lifetime: MaxLifetime,
    pub buckets: BTreeMap<String, Bucket>,
}

/// In seconds. `None`: not known here, only moxyd checks it.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MaxLifetime {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub read: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub read_url: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub write: Option<u64>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Bucket {
    pub public_url: PublicUrl,
    /// `None`: not enabled.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub files: Option<Files>,
    /// `None`: not enabled.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub images: Option<Images>,
    /// Objects without a tenant. `None`: this backend may do nothing with them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub no_tenant: Option<Place>,
    /// Only those with which this backend may do something.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub tenants: BTreeMap<String, Tenant>,
}

/// An object in the file, so that fields can be added.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Files {}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Images {
    /// Every format that a variant can have. Which ones one image has, depends on
    /// its source.
    #[serde(default)]
    pub variants: BTreeMap<String, Vec<String>>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Tenant {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parameter: Option<Parameter>,
    #[serde(flatten)]
    pub place: Place,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Parameter {
    pub name: String,
    pub pattern: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Place {
    /// Everybody can read here without a token.
    #[serde(default)]
    pub public: bool,
    /// Whether original images can be downloaded. Files always can.
    #[serde(default)]
    pub serve_orig: bool,
    #[serde(deserialize_with = "known_ops")]
    pub ops: Vec<Op>,
    /// Whether the backend may read all values at once.
    #[serde(default, skip_serializing_if = "is_false")]
    pub read_any: bool,
}

fn is_false(value: &bool) -> bool {
    !value
}

/// A newer moxyd can have operations that this SDK does not know, and so never
/// uses.
fn known_ops<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Vec<Op>, D::Error> {
    let names = Vec::<serde_json::Value>::deserialize(deserializer)?;
    let ops = names.into_iter().map(serde_json::from_value);
    Ok(ops.filter_map(Result::ok).collect())
}

impl Config {
    pub fn from_json(text: &str) -> Result<Self> {
        /// Read first, because another version may change everything else.
        #[derive(Deserialize)]
        struct Version {
            version: u32,
        }

        let fail = |err: serde_json::Error| {
            Error::InvalidConfig(format!("the config of the SDK is not valid: {err}"))
        };
        let Version { version } = serde_json::from_str(text).map_err(fail)?;
        check_version(version)?;
        serde_json::from_str(text).map_err(fail)
    }

    /// Always the same text for the same config, with a line break at the end.
    pub fn to_json(&self) -> String {
        let mut text = serde_json::to_string_pretty(self).expect("only strings, numbers and maps");
        text.push('\n');
        text
    }

    /// What nobody else checks.
    pub(crate) fn check(&self) -> Result<()> {
        check_version(self.version)?;
        if !is_token(&self.cookie) {
            let reason = "`cookie` is not a valid name of a cookie";
            return Err(Error::InvalidConfig(reason.into()));
        }
        Ok(())
    }
}

fn check_version(version: u32) -> Result<()> {
    match version == VERSION {
        true => Ok(()),
        false => Err(Error::InvalidConfig(format!(
            "the config of the SDK has version {version}, this SDK reads only {VERSION}"
        ))),
    }
}

/// As in RFC 6265.
fn is_token(name: &str) -> bool {
    !name.is_empty()
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&b))
}
