//! Many uploads into a slow storage, with a counting allocator. One test, so
//! that nothing else allocates at the same time:
//!
//! ```sh
//! cargo test -p moxyd_core --features internals --test memory
//! ```

use std::{
    alloc::{GlobalAlloc, Layout, System},
    collections::HashMap,
    sync::atomic::{AtomicUsize, Ordering::Relaxed},
    time::Duration,
};

use bytes::Bytes;
use futures::{future::join_all, stream};
use moxyd_auth::{
    Issuer, IssuerKey, MaxLifetime, Op as Operation, Rule, Scope, Secret, Signer, Upload,
};
use moxyd_core::{
    Access, Bucket, Core, CoreConfig, CoreLimits, Credentials, Error, Images, MediaType, Mode,
    OutputFormat, UploadPath, Variant, Visibility,
    internals::{Action, Op, faults},
};
use moxyd_image::{Limits, Output, SourceFormat, TransformConfig};
use moxyd_storage::{BackendConfig, BucketConfig, FsConfig, StorageConfig};
use tempfile::TempDir;

/// Sees only Rust allocations.
struct Counting;

static CURRENT: AtomicUsize = AtomicUsize::new(0);
static PEAK: AtomicUsize = AtomicUsize::new(0);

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

#[global_allocator]
static ALLOCATOR: Counting = Counting;

const MIB: u64 = 1 << 20;
const SOURCE_MEMORY: u64 = 16 * MIB;
const IMAGE_MEMORY: u64 = 256 * MIB;
/// Buffers of the storage and everything else.
const REST: u64 = 24 * MIB;
const UPLOADS: usize = 60;
const SLOW: Duration = Duration::from_secs(3);

fn config(dir: &TempDir) -> CoreConfig {
    let output = |width| Output {
        transform: TransformConfig {
            width: Some(width),
            ..Default::default()
        },
        format: OutputFormat::Jpeg,
        quality: None,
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
                    max_size: 4 * MIB,
                    max_pixels: 50_000_000,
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

async fn upload(core: &Core, photo: &'static [u8], announced: bool) -> Result<(), Error> {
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
    // As from a network: small parts that are allocated when they arrive.
    let body = stream::iter(
        photo
            .chunks(16 * 1024)
            .map(|part| Ok(Bytes::copy_from_slice(part))),
    );
    let size = announced.then_some(photo.len() as u64);
    core.upload(&area, &credentials, size, body).await.map(drop)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn slow_storage_does_not_fill_the_memory() {
    let photo: &[u8] = include_bytes!("../../moxyd_image/testdata/smooth.jpg");
    let dir = TempDir::new().unwrap();
    let core = Core::new(config(&dir)).unwrap();
    upload(&core, photo, true).await.unwrap();

    let before = CURRENT.load(Relaxed);
    PEAK.store(before, Relaxed);
    faults(&core).set(|op, _| match op {
        Op::Write => Action::Wait(SLOW),
        _ => Action::Pass,
    });
    let results = join_all((0..UPLOADS).map(|i| upload(&core, photo, i % 2 == 0))).await;
    let peak = (PEAK.load(Relaxed) - before) as u64;

    let stored = results.iter().filter(|result| result.is_ok()).count();
    println!("{stored} of {UPLOADS} stored, peak {} MiB", peak / MIB);
    assert!(stored > 0);
    assert!(stored < UPLOADS);
    for err in results.into_iter().filter_map(Result::err) {
        assert!(matches!(err, Error::Busy), "{err}");
    }
    assert!(peak < SOURCE_MEMORY + IMAGE_MEMORY + REST, "{peak}");

    // Everything is given back.
    faults(&core).clear();
    for _ in 0..5 {
        upload(&core, photo, false).await.unwrap();
    }
    let after = CURRENT.load(Relaxed);
    assert!(after < before + MIB as usize, "{before} -> {after}");
}
