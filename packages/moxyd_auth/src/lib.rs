//! Tokens and signed URLs of moxyd: backends issue them, the proxy verifies
//! them. No I/O, and the current time is always an argument.
//!
//! - [`Signer`] issues tokens and signs URLs.
//! - [`Urls`] checks and builds object URLs, without a secret.
//! - [`Verifier`] verifies tokens and signed URLs, and applies the rules of the
//!   issuer.
//!
//! Backends should use `moxyd_sdk`, which hides all of this. See `SPEC.md`.

mod access;
mod config;
mod error;
mod keys;
mod signer;
mod token;
mod url;
mod verifier;

pub use access::{Deletion, Grant, OnceToken, Param, Scope, Target, TargetTenant, Upload};
#[cfg(feature = "serde")]
pub use config::Issuers;
pub use config::{Issuer, IssuerKey, MaxLifetime, Op, Rule};
pub use error::{Error, Result};
pub use keys::{DerivedKey, Purpose, Secret, UnixDay};
pub use moxyd_types::{MediaType, ObjectId, Tenant};
pub use signer::Signer;
pub use url::{Expected, ObjectPath, ObjectUrl, PublicUrl, ROOT, UploadPath, UrlName, Urls};
pub use uuid::Uuid;
pub use verifier::{DeleteAccess, ExistsAccess, ReadAccess, UrlAccess, Verifier, WriteAccess};

/// The code in the README.
#[cfg(doctest)]
#[doc = include_str!("../README.md")]
struct Readme;
