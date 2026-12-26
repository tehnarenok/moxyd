//! What may be stored and read. Filled in by `moxyd_config`, which also resolves
//! inheritance: no field here means "inherited".

mod images;

use std::{collections::HashMap, time::Duration};

use moxyd_auth::Issuer;
use moxyd_image::Limits;
use moxyd_storage::StorageConfig;
use regex::Regex;

use crate::error::{Error, Result};

pub use images::{Images, Mode, Variant};

#[derive(Clone, Debug)]
pub struct CoreConfig {
    /// Has the same buckets as `buckets`.
    pub storage: StorageConfig,
    pub image_limits: Limits,
    pub issuers: Vec<Issuer>,
    pub limits: CoreLimits,
    pub buckets: HashMap<String, Bucket>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CoreLimits {
    /// Encoded source images in memory: uploads, and originals read for
    /// variants. In bytes.
    pub source_memory: u64,
    /// Longest pause between two parts of an upload.
    pub upload_idle_timeout: Duration,
    /// Longest upload of an image, because it is held in memory. Files have
    /// none.
    pub image_upload_timeout: Duration,
    /// Longest read or write of one image file. Then its memory is given back.
    pub image_storage_timeout: Duration,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Bucket {
    /// Rejects uploads without a tenant.
    pub require_tenant: bool,
    /// `None`: disabled.
    pub files: Option<Files>,
    /// `None`: disabled.
    pub images: Option<Images>,
    /// For objects without a tenant.
    pub no_tenant: Access,
    pub tenants: HashMap<String, Tenant>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Tenant {
    pub parameter: Option<Parameter>,
    pub access: Access,
}

/// What a tenant is divided by, for example a user id.
#[derive(Clone, Debug)]
pub struct Parameter {
    name: String,
    pattern: String,
    regex: Regex,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Access {
    pub visibility: Visibility,
    /// `None`: never expires.
    pub ttl: Option<Duration>,
    /// Whether original images can be downloaded. Files always can.
    pub serve_orig: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Visibility {
    Private,
    Public,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Files {
    /// In bytes.
    pub max_size: u64,
    /// `None`: every type.
    pub allow: Option<Vec<String>>,
    pub unknown: Unknown,
}

/// What happens to a file whose type is not recognised.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Unknown {
    Deny,
    Allow,
}

impl Parameter {
    /// `pattern` always matches the whole value.
    pub fn new(name: &str, pattern: &str) -> Result<Self> {
        // First on its own: `a)|(b` is valid only inside of the group, and would
        // then no longer match the whole value.
        compile(pattern)?;
        Ok(Self {
            name: name.into(),
            pattern: pattern.into(),
            regex: compile(&format!(r"\A(?:{pattern})\z"))?,
        })
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn matches(&self, value: &str) -> bool {
        self.regex.is_match(value)
    }
}

impl PartialEq for Parameter {
    fn eq(&self, other: &Self) -> bool {
        (&self.name, &self.pattern) == (&other.name, &other.pattern)
    }
}

impl Eq for Parameter {}

fn compile(pattern: &str) -> Result<Regex> {
    Regex::new(pattern).map_err(|err| {
        // The full text is a drawing of several lines.
        let text = err.to_string();
        let reason = text.lines().last().unwrap_or_default();
        let reason = reason.trim_start_matches("error: ");
        Error::InvalidConfig(format!("invalid regular expression: {reason}"))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn patterns_match_the_whole_value() {
        for (pattern, matches, others) in [
            (
                "[0-9]{1,3}",
                &["1", "123"][..],
                &["", "1234", "a1", "1a", "1\n"][..],
            ),
            // Without a group, only the ends would be anchored.
            ("a|b", &["a", "b"], &["ab", "ax", "xb"]),
            ("^a$", &["a"], &["aa", "a\n"]),
            ("(?m)^a$", &["a"], &["a\nb", "a\n"]),
        ] {
            let parameter = Parameter::new("id", pattern).unwrap();
            for value in matches {
                assert!(parameter.matches(value), "{parameter:?} {value:?}");
            }
            for value in others {
                assert!(!parameter.matches(value), "{parameter:?} {value:?}");
            }
        }
    }

    #[test]
    fn invalid_patterns() {
        for text in ["(", "a)|(b", "[a", "*"] {
            let err = Parameter::new("id", text).unwrap_err().to_string();
            assert!(!err.contains('\n'), "{err}");
        }
        assert_eq!(
            Parameter::new("id", "(").unwrap_err().to_string(),
            "invalid config: invalid regular expression: unclosed group"
        );
    }
}
