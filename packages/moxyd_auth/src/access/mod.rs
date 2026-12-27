//! What can be accessed, and which scope covers which target.

use moxyd_types::{MediaType, Tenant, is_name, is_value};

use crate::error::{Error, Result};

/// What a request wants to touch. Built by the proxy from the URL.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Target<'a> {
    pub bucket: &'a str,
    /// `None` for an object without a tenant.
    pub tenant: Option<TargetTenant<'a>>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TargetTenant<'a> {
    pub name: &'a str,
    /// `None` for a tenant without a parameter.
    pub value: Option<&'a str>,
}

impl<'a> Target<'a> {
    pub(crate) fn new(bucket: &'a str, tenant: Option<&'a Tenant>) -> Self {
        Self {
            bucket,
            tenant: tenant.map(|tenant| TargetTenant {
                name: &tenant.name,
                value: tenant.value.as_deref(),
            }),
        }
    }
}

/// Read access.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Grant {
    pub bucket: String,
    pub scope: Scope,
}

/// Permission to upload.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Upload {
    pub bucket: String,
    /// `Scope::Any` and `Param::Any` are rejected.
    pub scope: Scope,
    pub media: MediaType,
    /// In bytes. Can only lower the limit in the config of moxyd.
    pub max_size: Option<u64>,
}

/// Names a write token that works once, to remember that it was used.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct OnceToken {
    /// Unix day on which it expires. After it, nobody has to remember it.
    pub day: u64,
    /// SHA-256 of the token without its signature.
    pub hash: [u8; 32],
}

/// Permission to delete.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Deletion {
    pub bucket: String,
    /// `Scope::Any` and `Param::Any` are rejected.
    pub scope: Scope,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Scope {
    /// Only objects without a tenant.
    NoTenant,
    Tenant {
        name: String,
        param: Param,
    },
    /// The whole bucket.
    Any,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Param {
    /// A tenant without a parameter. Gives no access to one that has it.
    None,
    Exact(String),
    /// The whole tenant: every value, or one without a parameter.
    Any,
}

impl Scope {
    /// The bucket is compared by the caller.
    pub(crate) fn covers(&self, tenant: Option<TargetTenant>) -> bool {
        match (self, tenant) {
            (Self::Any, _) | (Self::NoTenant, None) => true,
            (Self::Tenant { name, param }, Some(tenant)) => {
                name == tenant.name
                    && match (param, tenant.value) {
                        (Param::None, None) | (Param::Any, _) => true,
                        (Param::Exact(value), Some(target)) => value == target,
                        _ => false,
                    }
            }
            _ => false,
        }
    }

    pub(crate) fn has_any(&self) -> bool {
        matches!(
            self,
            Self::Any
                | Self::Tenant {
                    param: Param::Any,
                    ..
                }
        )
    }

    fn validate(&self) -> Result<()> {
        let Self::Tenant { name, param } = self else {
            return Ok(());
        };
        if !is_name(name) {
            return Err(Error::InvalidRequest("invalid tenant name"));
        }
        match param {
            Param::Exact(value) if !is_value(value) => {
                Err(Error::InvalidRequest("invalid tenant value"))
            }
            _ => Ok(()),
        }
    }
}

pub(crate) fn validate_area(bucket: &str, scope: &Scope) -> Result<()> {
    if !is_name(bucket) {
        return Err(Error::InvalidRequest("invalid bucket name"));
    }
    scope.validate()
}

/// For uploads and deletion, which name exactly one place.
pub(crate) fn validate_exact_area(bucket: &str, scope: &Scope) -> Result<()> {
    if scope.has_any() {
        return Err(Error::InvalidRequest("`Any` is only for reading"));
    }
    validate_area(bucket, scope)
}

/// In URLs and in tokens.
pub(crate) fn media_name(media: MediaType) -> &'static str {
    match media {
        MediaType::Files => "files",
        MediaType::Images => "images",
    }
}

pub(crate) fn parse_media(name: &str) -> Option<MediaType> {
    [MediaType::Files, MediaType::Images]
        .into_iter()
        .find(|&media| media_name(media) == name)
}
