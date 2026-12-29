//! Shared by the tests of the memory: a counting allocator, and an installation
//! with little memory for uploads.
#![allow(dead_code)]

use std::{
    alloc::{GlobalAlloc, Layout, System},
    collections::HashMap,
    sync::atomic::{AtomicUsize, Ordering::Relaxed},
    time::Duration,
};

use bytes::Bytes;
use futures::{Stream, stream};
use moxyd_auth::{
    Issuer, IssuerKey, MaxLifetime, Op as Operation, Rule, Scope, Secret, Signer, Upload,
};
use moxyd_core::{
    Access, BoxError, Bucket, Core, CoreConfig, CoreLimits, Credentials, Error, Images, MediaType,
    Mode, OutputFormat, UploadPath, Variant, Visibility,
};
use moxyd_image::{Limits, Output, SourceFormat, TransformConfig};
use moxyd_storage::{BackendConfig, BucketConfig, FsConfig, StorageConfig};
use tempfile::TempDir;

/// Sees only Rust allocations.
pub struct Counting;

pub static CURRENT: AtomicUsize = AtomicUsize::new(0);
pub static PEAK: AtomicUsize = AtomicUsize::new(0);

// SAFETY: everything is passed on to the system allocator.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let current = CURRENT.fetch_add(layout.size(), Relaxed) + layout.size();
        PEAK.fetch_max(current, Relaxed);
        unsafe { System.alloc(layout) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        CURRENT.fetch_sub(layout.size(), Relaxed);
        unsafe { System.dealloc(ptr, layout) }
    }
}

pub const MIB: u64 = 1 << 20;
pub const SOURCE_MEMORY: u64 = 16 * MIB;
pub const IMAGE_MEMORY: u64 = 256 * MIB;
/// Buffers of the storage and everything else.
pub const REST: u64 = 24 * MIB;
pub const UPLOADS: usize = 60;
pub const SLOW: Duration = Duration::from_secs(3);

pub fn config(dir: &TempDir) -> CoreConfig {
    let output = |width| Output {
        transform: TransformConfig {
            width: Some(width),
            ..Default::default()
        },
        format: OutputFormat::Jpeg,
        quality: None,
        tiles: None,
    };
    let variant = Variant {
        mode: Mode::Sync,
        outputs: SourceFormat::ALL
            .map(|source| (source, vec![output(1600)]))
            .into(),
    };
    CoreConfig {
        storage: StorageConfig {
            storages: HashMap::from([(
                "main".into(),
                BackendConfig::Fs(FsConfig {
                    path: dir.path().into(),
                    prefix: None,
                }),
            )]),
            encryption: None,
            buckets: HashMap::from([(
                "photos".into(),
                BucketConfig {
                    storage: "main".into(),
                    encryption: false,
                    allow_plaintext: false,
                },
            )]),
        },
        image_limits: Limits {
            max_jobs: 2,
            max_memory: IMAGE_MEMORY,
            max_queue: UPLOADS,
            ..Limits::default()
        },
        issuers: vec![Issuer {
            name: "app".into(),
            keys: vec![IssuerKey {
                id: "app".into(),
                secret: secret(),
            }],
            max_lifetime: MaxLifetime::default(),
            allow: vec![Rule {
                bucket: "photos".into(),
                no_tenant: true,
                tenants: vec![],
                any_param: false,
                ops: vec![Operation::WriteMany],
            }],
        }],
        limits: CoreLimits {
            upload_memory: SOURCE_MEMORY,
            source_memory: SOURCE_MEMORY,
            file_uploads: 32,
            variant_wait: Duration::from_secs(50),
            max_waiting_variants: 1000,
            upload_idle_timeout: Duration::from_secs(30),
            image_upload_timeout: Duration::from_secs(300),
            image_storage_timeout: Duration::from_secs(60),
        },
        buckets: HashMap::from([(
            "photos".into(),
            Bucket {
                require_tenant: false,
                files: None,
                images: Some(Images {
                    max_size: (4 * MIB).into(),
                    max_pixels: 50_000_000.into(),
                    variants: HashMap::from([("large".into(), variant)]),
                }),
                no_tenant: Access {
                    visibility: Visibility::Private,
                    ttl: None,
                    serve_orig: false,
                },
                tenants: HashMap::new(),
            },
        )]),
    }
}

fn secret() -> Secret {
    Secret::from_base64("AAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh8=").unwrap()
}

pub async fn upload(core: &Core, photo: &'static [u8], announced: bool) -> Result<(), Error> {
    // As from a network: small parts that are allocated when they arrive.
    let body = stream::iter(
        photo
            .chunks(16 * 1024)
            .map(|part| Ok(Bytes::copy_from_slice(part))),
    );
    let size = announced.then_some(photo.len() as u64);
    upload_stream(core, size, body).await
}

pub async fn upload_stream(
    core: &Core,
    size: Option<u64>,
    body: impl Stream<Item = Result<Bytes, BoxError>> + Send + 'static,
) -> Result<(), Error> {
    let area = UploadPath {
        bucket: "photos".into(),
        tenant: None,
        media: MediaType::Images,
    };
    let token = Signer::new("app", secret())
        .unwrap()
        .reusable_write_token(
            &Upload {
                bucket: "photos".into(),
                scope: Scope::NoTenant,
                media: MediaType::Images,
                max_size: None,
            },
            Duration::from_secs(60),
            std::time::SystemTime::now(),
        )
        .unwrap();
    let credentials = Credentials {
        upload_token: Some(&token),
        ..Default::default()
    };
    core.upload(&area, &credentials, size, body).await.map(drop)
}
