//! The whole crate on a filesystem that can be slow or broken, with a clock that
//! can be set. See `SPEC.md`, section 13.

mod access;
mod log;
mod once;
mod original;
mod read;
mod tiff;
mod tiles;
mod upload;

use std::{
    collections::HashMap,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use bytes::Bytes;
use futures::{Stream, TryStreamExt, stream};
use moxyd_auth::{
    Deletion, Grant, Issuer, IssuerKey, MaxLifetime, Op as Operation, Param, Rule, Scope, Secret,
    Signer, Upload, Urls,
};
use moxyd_image::{Limits, Output, SourceFormat, TransformConfig};
use moxyd_storage::{
    BackendConfig, BucketConfig, EncryptionConfig, EncryptionKey, FsConfig, Part, SecretKey,
    StorageConfig,
};
use tempfile::TempDir;

use crate::{
    internals::{Action, Op},
    *,
};

/// 2026-12-25 09:00 UTC.
const NOW: u64 = 1_798_189_200;
const HOUR: Duration = Duration::from_secs(3600);
const DAY: Duration = Duration::from_secs(86_400);
const BUCKET: &str = "my-bucket";
const MAX_FILE: u64 = 100_000;
const MAX_IMAGE: u64 = 1 << 20;

type Place = Option<(&'static str, Option<&'static str>)>;
const USER: Place = Some(("users", Some("123")));
const PUBLIC: Place = Some(("public", None));

struct Env {
    core: Core,
    signer: Signer,
    dir: TempDir,
}

fn at(secs: u64) -> SystemTime {
    UNIX_EPOCH + Duration::from_secs(secs)
}

fn ms(ms: u64) -> Duration {
    Duration::from_millis(ms)
}

fn secret(byte: u8) -> Secret {
    use base64::Engine;
    let text = base64::engine::general_purpose::STANDARD.encode([byte; 32]);
    Secret::from_base64(&text).unwrap()
}

fn issuer(name: &str, byte: u8, no_tenant: bool, tenants: &[&str]) -> Issuer {
    Issuer {
        name: name.into(),
        keys: vec![IssuerKey {
            id: name.into(),
            secret: secret(byte),
        }],
        max_lifetime: MaxLifetime::default(),
        allow: vec![Rule {
            bucket: BUCKET.into(),
            no_tenant,
            tenants: tenants.iter().map(|&name| name.into()).collect(),
            any_param: true,
            ops: vec![
                Operation::Read,
                Operation::ReadUrl,
                Operation::Write,
                Operation::WriteMany,
                Operation::Delete,
            ],
        }],
    }
}

fn variant(mode: Mode, width: u32, png: &[OutputFormat], others: &[OutputFormat]) -> Variant {
    let output = |&format| Output {
        transform: TransformConfig {
            width: Some(width),
            ..Default::default()
        },
        format,
        quality: None,
        tiles: None,
    };
    Variant {
        mode,
        outputs: SourceFormat::ALL
            .map(|source| match source {
                SourceFormat::Png => (source, png.iter().map(output).collect()),
                _ => (source, others.iter().map(output).collect()),
            })
            .into(),
    }
}

/// `users` has a value, 90 days of TTL and serves originals. `public` is public.
/// Objects without a tenant are private and do not serve originals of images.
fn config(dir: &TempDir) -> CoreConfig {
    use OutputFormat::{Jpeg, Png, Webp};

    let access = |visibility, ttl, serve_orig| Access {
        visibility,
        ttl,
        serve_orig,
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
            encryption: Some(EncryptionConfig {
                active_key: 1,
                keys: vec![EncryptionKey {
                    id: 1,
                    key: SecretKey::new([7; 32]),
                }],
            }),
            buckets: HashMap::from([(
                BUCKET.into(),
                BucketConfig {
                    storage: "main".into(),
                    encryption: true,
                    allow_plaintext: false,
                },
            )]),
        },
        image_limits: Limits {
            max_jobs: 2,
            max_queue: 200,
            ..Limits::default()
        },
        issuers: vec![
            issuer("app", 1, true, &["users", "public"]),
            issuer("other", 2, false, &["public"]),
        ],
        limits: CoreLimits {
            upload_memory: 8 << 20,
            source_memory: 8 << 20,
            file_uploads: 32,
            variant_wait: Duration::from_secs(50),
            max_waiting_variants: 1000,
            upload_idle_timeout: ms(5000),
            image_upload_timeout: ms(20_000),
            image_storage_timeout: ms(20_000),
        },
        buckets: HashMap::from([(
            BUCKET.into(),
            Bucket {
                require_tenant: false,
                files: Some(Files {
                    max_size: MAX_FILE,
                    allow: None,
                    unknown: Unknown::Allow,
                }),
                images: Some(Images {
                    max_size: MAX_IMAGE.into(),
                    max_pixels: 1_000_000.into(),
                    variants: HashMap::from([
                        (
                            "lazy".into(),
                            variant(Mode::Lazy, 20, &[Webp, Png], &[Webp, Jpeg]),
                        ),
                        (
                            "first".into(),
                            variant(Mode::DefaultSync, 30, &[Webp, Png], &[Webp, Jpeg]),
                        ),
                        (
                            "all".into(),
                            variant(Mode::Sync, 40, &[Webp, Png], &[Webp, Jpeg]),
                        ),
                    ]),
                }),
                no_tenant: access(Visibility::Private, None, false),
                tenants: HashMap::from([
                    (
                        "users".into(),
                        Tenant {
                            parameter: Some(Parameter::new("id", ".{1,20}").unwrap()),
                            access: access(Visibility::Private, Some(90 * DAY), true),
                        },
                    ),
                    (
                        "public".into(),
                        Tenant {
                            parameter: None,
                            access: access(Visibility::Public, None, false),
                        },
                    ),
                ]),
            },
        )]),
    }
}

/// `small` and a `full` one in the size of the source, both made at the upload.
/// Of `full`, 8 MiB are enough for the JPEG of 1000x1000 pixels, but not for
/// the WebP.
fn heavy_variant(config: &mut CoreConfig, max_job_memory: u64) {
    use OutputFormat::{Jpeg, Webp};

    let formats = &[Webp, Jpeg];
    let small = variant(Mode::Sync, 40, formats, formats);
    let mut full = small.clone();
    for output in full.outputs.values_mut().flatten() {
        output.transform = TransformConfig::default();
    }
    config.image_limits.max_job_memory = Some(max_job_memory);
    let images = config.buckets.get_mut(BUCKET).unwrap().images.as_mut();
    images.unwrap().variants = HashMap::from([("small".into(), small), ("full".into(), full)]);
}

impl Env {
    fn new() -> Self {
        Self::with(|_| {})
    }

    fn with(change: impl FnOnce(&mut CoreConfig)) -> Self {
        let dir = TempDir::new().unwrap();
        let mut config = config(&dir);
        change(&mut config);
        Self {
            core: start(config),
            signer: Signer::new("app", secret(1)).unwrap(),
            dir,
        }
    }

    /// The same storage after a restart with another config.
    fn restart(&self, change: impl FnOnce(&mut CoreConfig)) -> Core {
        let mut config = config(&self.dir);
        change(&mut config);
        start(config)
    }

    fn upload_token(&self, area: &UploadPath, max_size: Option<u64>) -> String {
        let upload = Upload {
            bucket: area.bucket.clone(),
            scope: scope(area.tenant.as_ref()),
            media: area.media,
            max_size,
        };
        self.signer.write_token(&upload, HOUR, at(NOW)).unwrap()
    }

    fn cookie(&self, place: Place) -> String {
        read_token(&self.signer, place, NOW)
    }

    async fn upload(&self, area: &UploadPath, data: impl Into<Bytes>) -> Result<Uploaded> {
        let data = data.into();
        self.upload_stream(area, Some(data.len() as u64), stream::iter([Ok(data)]))
            .await
    }

    async fn upload_stream(
        &self,
        area: &UploadPath,
        size: Option<u64>,
        body: impl Stream<Item = Result<Bytes, BoxError>> + Send + 'static,
    ) -> Result<Uploaded> {
        let token = self.upload_token(area, None);
        let credentials = Credentials {
            upload_token: Some(&token),
            ..Default::default()
        };
        self.core.upload(area, &credentials, size, body).await
    }

    fn open(
        &self,
        object: &ObjectId,
        name: &str,
        place: Place,
        accepted: &[OutputFormat],
    ) -> Result<Found> {
        let cookie = self.cookie(place);
        let credentials = Credentials {
            cookies: vec![&cookie],
            ..Default::default()
        };
        self.core.open(&path(object, name), &credentials, accepted)
    }

    /// As user 123.
    async fn read(&self, object: &ObjectId, name: &str, accepted: &[OutputFormat]) -> Result<Read> {
        self.open(object, name, USER, accepted)?.read(..).await
    }

    fn break_storage(&self, rule: impl Fn(Op, Option<&Part>) -> Action + Send + Sync + 'static) {
        internals::faults(&self.core).set(rule);
    }

    fn repair_storage(&self) {
        internals::faults(&self.core).clear();
    }

    fn take_calls(&self) -> Vec<(Op, &'static str)> {
        internals::faults(&self.core)
            .take_calls()
            .into_iter()
            .map(|(op, part)| (op, part_name(part.as_ref())))
            .collect()
    }

    /// Names of all stored files of objects, sorted.
    fn files(&self) -> Vec<String> {
        fn walk(dir: &std::path::Path, files: &mut Vec<String>) {
            // Missing if nothing was ever stored.
            for entry in std::fs::read_dir(dir).into_iter().flatten() {
                let path = entry.unwrap().path();
                match path.is_dir() {
                    true => walk(&path, files),
                    false => files.push(path.file_name().unwrap().to_str().unwrap().into()),
                }
            }
        }
        let mut files = Vec::new();
        walk(&self.dir.path().join("moxyd_data"), &mut files);
        files.sort();
        files
    }

    async fn wait_until_idle(&self) {
        let inner = &self.core.inner;
        let is_idle = || {
            inner.running.is_empty()
                && inner.upload_memory.is_free()
                && inner.source_memory.is_free()
        };
        wait_for(is_idle).await;
    }
}

/// The folder or the file with this name.
fn walk_to(dir: &std::path::Path, name: &str) -> std::path::PathBuf {
    let mut dirs = vec![dir.to_owned()];
    while let Some(dir) = dirs.pop() {
        if dir.file_name().unwrap() == name {
            return dir;
        }
        if dir.is_dir() {
            let entries = std::fs::read_dir(&dir).unwrap();
            dirs.extend(entries.map(|entry| entry.unwrap().path()));
        }
    }
    panic!("no {name}");
}

fn start(config: CoreConfig) -> Core {
    let core = Core::new(config).unwrap();
    internals::set_now(&core, at(NOW));
    core
}

async fn wait_for(mut done: impl FnMut() -> bool) {
    for _ in 0..1000 {
        if done() {
            return;
        }
        tokio::time::sleep(ms(10)).await;
    }
    panic!("it did not happen");
}

fn part_name(part: Option<&Part>) -> &'static str {
    match part {
        Some(Part::Orig) => "_orig",
        Some(Part::Meta) => "_meta",
        Some(Part::Variant(_)) => "variant",
        None => "all",
    }
}

fn tenant(place: Place) -> Option<moxyd_storage::Tenant> {
    place.map(|(name, value)| moxyd_storage::Tenant {
        name: name.into(),
        value: value.map(Into::into),
    })
}

fn scope(tenant: Option<&moxyd_storage::Tenant>) -> Scope {
    match tenant {
        None => Scope::NoTenant,
        Some(tenant) => Scope::Tenant {
            name: tenant.name.clone(),
            param: tenant.value.clone().map_or(Param::None, Param::Exact),
        },
    }
}

fn read_token(signer: &Signer, place: Place, now: u64) -> String {
    let grant = Grant {
        bucket: BUCKET.into(),
        scope: scope(tenant(place).as_ref()),
    };
    signer.read_token(&[grant], HOUR, at(now)).unwrap()
}

fn area(place: Place, media: MediaType) -> UploadPath {
    UploadPath {
        bucket: BUCKET.into(),
        tenant: tenant(place),
        media,
    }
}

fn path(object: &ObjectId, name: &str) -> ObjectPath {
    ObjectPath {
        object: object.clone(),
        name: match name {
            "_orig" => UrlName::Orig,
            name => UrlName::Variant(name.into()),
        },
    }
}

async fn body(read: Read) -> Vec<u8> {
    let chunks: Vec<Bytes> = read.body.try_collect().await.unwrap();
    chunks.concat()
}

/// A gray gradient. Written by hand, because the size can be anything, and
/// without compression.
fn png(width: u32, height: u32) -> Vec<u8> {
    let pixels = (0..height).flat_map(|y| (0..width).map(move |x| (x + y) as u8));
    png_of(width, height, &pixels.collect::<Vec<_>>())
}

fn png_of(width: u32, height: u32, pixels: &[u8]) -> Vec<u8> {
    let mut rows = Vec::new();
    for row in pixels.chunks(width as usize) {
        rows.push(0);
        rows.extend(row);
    }

    let (mut a, mut b) = (1_u32, 0_u32);
    for &byte in &rows {
        a = (a + u32::from(byte)) % 65521;
        b = (b + a) % 65521;
    }
    let mut data = vec![0x78, 0x01];
    let blocks = rows.chunks(65535).count();
    for (i, block) in rows.chunks(65535).enumerate() {
        data.push(u8::from(i + 1 == blocks));
        data.extend((block.len() as u16).to_le_bytes());
        data.extend((!(block.len() as u16)).to_le_bytes());
        data.extend(block);
    }
    data.extend((b << 16 | a).to_be_bytes());

    let mut header = [width.to_be_bytes(), height.to_be_bytes()].concat();
    header.extend([8, 0, 0, 0, 0]);
    let mut out = b"\x89PNG\r\n\x1a\n".to_vec();
    for (name, content) in [(b"IHDR", header), (b"IDAT", data), (b"IEND", vec![])] {
        out.extend((content.len() as u32).to_be_bytes());
        let content = [&name[..], &content].concat();
        let crc = content.iter().fold(u32::MAX, |crc, &byte| {
            (0..8).fold(crc ^ u32::from(byte), |crc, _| {
                (crc >> 1) ^ (0xedb8_8320 & (crc & 1).wrapping_neg())
            })
        });
        out.extend(content);
        out.extend((!crc).to_be_bytes());
    }
    out
}

/// The header is valid, the pixels are not.
fn damaged_png() -> Vec<u8> {
    let mut data = png(100, 100);
    data.truncate(200);
    data
}

fn jpeg() -> Vec<u8> {
    include_bytes!("../../../moxyd_image/tests/fixtures/progressive.jpg").to_vec()
}

fn heic() -> Vec<u8> {
    include_bytes!("../../../moxyd_image/tests/fixtures/small.heic").to_vec()
}

#[tokio::test]
async fn invalid_configs() {
    let dir = TempDir::new().unwrap();
    let check = |change: fn(&mut CoreConfig), expected: &str| {
        let mut config = config(&dir);
        change(&mut config);
        match Core::new(config) {
            Err(Error::InvalidConfig(reason)) => assert!(reason.contains(expected), "{reason}"),
            other => panic!("{expected}: {other:?}"),
        }
    };
    fn bucket(config: &mut CoreConfig) -> &mut Bucket {
        config.buckets.get_mut(BUCKET).unwrap()
    }

    check(|c| c.buckets.clear(), "other buckets");
    check(|c| c.storage.buckets.clear(), "other buckets");
    check(|c| c.storage.storages.clear(), "unknown storage");
    check(|c| c.issuers[0].keys.clear(), "no keys");
    check(|c| c.image_limits.max_jobs = 0, "max_jobs");
    check(|c| c.limits.upload_memory = MAX_IMAGE - 1, "upload_memory");
    check(|c| c.limits.upload_memory = u64::MAX, "upload_memory");
    check(|c| c.limits.file_uploads = 0, "file_uploads");
    check(|c| c.limits.max_waiting_variants = 0, "max_waiting");
    check(|c| c.limits.source_memory = MAX_IMAGE - 1, "source_memory");
    check(|c| c.limits.source_memory = u64::MAX, "source_memory");
    check(
        |c| bucket(c).files.as_mut().unwrap().allow = Some(vec!["pdf".into(), "doc".into()]),
        "\"doc\"",
    );
    check(
        |c| {
            let variants = &mut bucket(c).images.as_mut().unwrap().variants;
            let lazy = variants.remove("lazy").unwrap();
            variants.insert("_orig".into(), lazy);
        },
        "\"_orig\"",
    );
    check(
        |c| {
            let variants = &mut bucket(c).images.as_mut().unwrap().variants;
            variants.get_mut("lazy").unwrap().outputs.clear();
        },
        "\"lazy\"",
    );

    let mut exact = config(&dir);
    exact.limits.source_memory = MAX_IMAGE;
    exact.limits.upload_memory = MAX_IMAGE;
    let core = Core::new(exact).unwrap();
    core.check().await.unwrap();
}

#[tokio::test]
async fn shutdown_waits_and_refuses() {
    let env = Env::new();
    let object = env
        .upload(&area(USER, MediaType::Images), png(50, 50))
        .await;
    let object = object.unwrap().object;
    env.break_storage(|op, part| match (op, part) {
        (Op::Write, Some(Part::Variant(_))) => Action::Wait(ms(300)),
        _ => Action::Pass,
    });
    // The client has its answer, the write is still running.
    env.read(&object, "lazy.webp", &[]).await.unwrap();
    assert!(!env.core.inner.running.is_empty());

    env.core.shutdown(ms(10_000)).await;
    assert!(env.core.inner.running.is_empty());

    let refused = env.read(&object, "lazy.png", &[]).await;
    assert!(matches!(refused, Err(Error::Busy)));
    let refused = env.upload(&area(USER, MediaType::Files), "a").await;
    assert!(matches!(refused, Err(Error::Busy)));
    // What exists can still be read.
    env.read(&object, "lazy.webp", &[]).await.unwrap();
    env.read(&object, "_orig", &[]).await.unwrap();
}

#[tokio::test]
async fn shutdown_stops_at_the_timeout() {
    let env = Env::new();
    env.break_storage(|op, _| match op {
        Op::Write => Action::Wait(HOUR),
        _ => Action::Pass,
    });
    let area = area(USER, MediaType::Files);
    let upload = env.upload(&area, "text");
    let stop = async {
        tokio::time::sleep(ms(100)).await;
        env.core.shutdown(ms(100)).await;
    };
    let (upload, ()) = tokio::time::timeout(ms(5000), futures::future::join(upload, stop))
        .await
        .unwrap();
    assert!(matches!(upload, Err(Error::Busy)));
    assert_eq!(env.files(), [""; 0]);
}
