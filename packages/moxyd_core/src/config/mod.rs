//! What may be stored and read. Filled in by `moxyd_config`, which also resolves
//! inheritance: no field here means "inherited".

mod images;

use std::{collections::HashMap, time::Duration};

pub use images::{Images, Mode, SourceLimit, TILES_INFO, Variant};
use moxyd_auth::Issuer;
use moxyd_image::Limits;
use moxyd_storage::StorageConfig;
pub use moxyd_types::Parameter;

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
    /// Encoded images that are being uploaded. In bytes.
    pub upload_memory: u64,
    /// Encoded originals that are read for variants. In bytes. Apart from
    /// `upload_memory`, so that uploads never stop anyone from reading.
    pub source_memory: u64,
    /// Uploads of files at once. Each holds one part of the file in memory.
    pub file_uploads: usize,
    /// Longest wait of a request for a variant that is not stored yet. The
    /// generation goes on afterwards.
    pub variant_wait: Duration,
    /// Variants that wait for their generation.
    pub max_waiting_variants: usize,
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
