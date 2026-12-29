//! Object storage for moxyd: the only crate that talks to a backend.
//!
//! Callers describe *what* they want with an [`ObjectKey`]. Paths, file names,
//! encryption headers and OpenDAL types never leave this crate. See `SPEC.md`.

mod config;
mod constants;
mod crypto;
mod error;
mod path;
mod storage;
mod tree;

pub use config::{
    BackendConfig, BucketConfig, EncryptionConfig, EncryptionKey, FsConfig, S3Config, SecretKey,
    StorageConfig,
};
pub use error::{BoxError, Error, Result};
pub use moxyd_types::{MediaType, ObjectId, Tenant};
pub use storage::{FileVersion, ReadObject, Storage, TokenName, TokenUse};
pub use tree::{ObjectKey, Part};

/// The code in the README.
#[cfg(doctest)]
#[doc = include_str!("../README.md")]
struct Readme;
