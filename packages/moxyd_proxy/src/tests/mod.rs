//! The whole crate with a real `Core` on a temporary folder. See `SPEC.md`,
//! section 11.

mod cors;
mod reading;
mod routes;
mod server;
mod uploads;

use std::{
    collections::HashMap,
    time::{Duration, SystemTime},
};

use axum::{
    body::Body,
    http::{HeaderMap, Request, StatusCode},
    response::Response,
};
use http_body_util::BodyExt;
use moxyd_auth::{
    Grant, Issuer, IssuerKey, MaxLifetime, Op as Operation, Param, Rule, Scope, Secret, Signer,
    Upload, Urls,
};
use moxyd_core::{
    Access, Bucket, Core, CoreConfig, CoreLimits, Files, Images, MediaType, Mode, OutputFormat,
    Parameter, Tenant, Unknown, Variant, Visibility,
    internals::{Action, faults, set_now},
};
use moxyd_image::{Limits, Output, SourceFormat, TransformConfig};
use moxyd_storage::{
    BackendConfig, BucketConfig, EncryptionConfig, EncryptionKey, FsConfig, SecretKey,
    StorageConfig,
};
use serde_json::Value;
use tempfile::TempDir;
use tower::ServiceExt;

use crate::*;

const HOUR: Duration = Duration::from_secs(3600);
const DAY: Duration = Duration::from_secs(86_400);
const MAX_AGE: Duration = Duration::from_secs(1000);
const MAX_FILE: u64 = 300_000;
const SITE: &str = "https://app.example.com";

/// Encrypted. Everything but `public` is private.
const SAFE: &str = "safe";
/// Not encrypted, everything is public.
const OPEN: &str = "open";
/// Uploads need a tenant, and only PDF is allowed.
const STRICT: &str = "strict";

const USER: &str = "/users/123";
const REVALIDATE: &str = "/cdn";
const PUBLIC: &str = "/public";

fn ms(ms: u64) -> Duration {
    Duration::from_millis(ms)
}

struct Env {
    proxy: Proxy,
    core: Core,
    signer: Signer,
    _dir: TempDir,
}

struct Answer {
    status: StatusCode,
    headers: HeaderMap,
    body: Vec<u8>,
}

fn secret() -> Secret {
    use base64::Engine;
    let text = base64::engine::general_purpose::STANDARD.encode([1; 32]);
    Secret::from_base64(&text).unwrap()
}

fn variant(formats: &[OutputFormat], png: &[OutputFormat]) -> Variant {
    let outputs = |formats: &[OutputFormat]| {
        let output = |&format| Output {
            transform: TransformConfig {
                width: Some(20),
                ..Default::default()
            },
            format,
            quality: None,
            tiles: None,
        };
        formats.iter().map(output).collect()
    };
    Variant {
        mode: Mode::Lazy,
        outputs: SourceFormat::ALL
            .map(|source| match source {
                SourceFormat::Png => (source, outputs(png)),
                _ => (source, outputs(formats)),
            })
            .into(),
    }
}

fn core_config(dir: &TempDir) -> CoreConfig {
    use OutputFormat::{Jpeg, Png, Webp};
    use Visibility::{Private, Public};

    let access = |visibility, ttl, serve_orig| Access {
        visibility,
        ttl,
        serve_orig,
    };
    let tenant = |name: &str, access| {
        let tenant = Tenant {
            parameter: None,
            access,
        };
        (name.to_owned(), tenant)
    };
    let files = Files {
        max_size: MAX_FILE,
        allow: None,
        unknown: Unknown::Allow,
    };
    let images = Images {
        max_size: (1 << 20).into(),
        max_pixels: 1_000_000.into(),
        variants: HashMap::from([
            ("small".into(), variant(&[Webp, Jpeg], &[Webp, Png])),
            ("same".into(), variant(&[Webp, Jpeg], &[Webp, Jpeg])),
        ]),
    };
    let safe = Bucket {
        require_tenant: false,
        files: Some(files.clone()),
        images: Some(images),
        no_tenant: access(Private, None, false),
        tenants: HashMap::from([
            (
                "users".into(),
                Tenant {
                    parameter: Some(Parameter::new("id", "[0-9]+").unwrap()),
                    access: access(Private, Some(90 * DAY), true),
                },
            ),
            tenant("cdn", access(Private, None, true)),
            tenant("public", access(Public, Some(90 * DAY), true)),
        ]),
    };
    let open = Bucket {
        images: None,
        no_tenant: access(Public, None, false),
        tenants: HashMap::new(),
        ..safe.clone()
    };
    let strict = Bucket {
        require_tenant: true,
        files: Some(Files {
            allow: Some(vec!["pdf".into()]),
            unknown: Unknown::Deny,
            ..files
        }),
        tenants: HashMap::from([tenant("a", access(Private, None, false))]),
        ..open.clone()
    };

    let names = [SAFE, OPEN, STRICT];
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
            buckets: names
                .map(|name| {
                    let bucket = BucketConfig {
                        storage: "main".into(),
                        encryption: name == SAFE,
                        allow_plaintext: false,
                    };
                    (name.into(), bucket)
                })
                .into(),
        },
        image_limits: Limits::default(),
        issuers: vec![Issuer {
            name: "app".into(),
            keys: vec![IssuerKey {
                id: "app".into(),
                secret: secret(),
            }],
            max_lifetime: MaxLifetime::default(),
            allow: names
                .into_iter()
                .map(|name| {
                    let tenants = match name {
                        SAFE => &["users", "cdn", "public"][..],
                        STRICT => &["a"],
                        _ => &[],
                    };
                    Rule {
                        bucket: name.into(),
                        no_tenant: true,
                        tenants: tenants.iter().map(|&name| name.into()).collect(),
                        any_param: true,
                        ops: vec![Operation::Read, Operation::ReadUrl, Operation::Write],
                    }
                })
                .collect(),
        }],
        limits: CoreLimits {
            upload_memory: 8 << 20,
            source_memory: 8 << 20,
            file_uploads: 32,
            variant_wait: Duration::from_secs(50),
            max_waiting_variants: 1000,
            upload_idle_timeout: ms(1000),
            image_upload_timeout: ms(20_000),
            image_storage_timeout: ms(20_000),
        },
        buckets: HashMap::from([
            (SAFE.into(), safe),
            (OPEN.into(), open),
            (STRICT.into(), strict),
        ]),
    }
}

fn proxy_config() -> ProxyConfig {
    let caching = |cdn| Caching {
        cdn,
        max_age: MAX_AGE,
    };
    let bucket = |name: &str, cors| {
        let bucket = BucketHttp {
            public_url: PublicUrl {
                base: "https://media.example.com".into(),
                with_moxyd: true,
            },
            cors,
            session: false,
            no_tenant: caching(Cdn::None),
            tenants: HashMap::from([
                ("users".into(), caching(Cdn::None)),
                ("cdn".into(), caching(Cdn::Revalidate)),
                ("public".into(), caching(Cdn::None)),
            ]),
        };
        (name.to_owned(), bucket)
    };
    ProxyConfig {
        listen: "127.0.0.1:0".parse().unwrap(),
        cookie: "moxyd_token".into(),
        cors: Cors::Origins(vec!["https://other.example.com".into()]),
        response_idle_timeout: ms(1000),
        shutdown_timeout: ms(5000),
        buckets: HashMap::from([
            bucket(SAFE, Cors::Origins(vec![SITE.into()])),
            bucket(OPEN, Cors::Any),
            bucket(STRICT, Cors::None),
        ]),
    }
}

impl Env {
    fn new() -> Self {
        Self::with(|_, _| {})
    }

    fn with(change: impl FnOnce(&mut CoreConfig, &mut ProxyConfig)) -> Self {
        let dir = TempDir::new().unwrap();
        let (mut core, mut proxy) = (core_config(&dir), proxy_config());
        change(&mut core, &mut proxy);
        let core = Core::new(core).unwrap();
        Self {
            proxy: Proxy::new(core.clone(), proxy).unwrap(),
            core,
            signer: Signer::new("app", secret()).unwrap(),
            _dir: dir,
        }
    }

    async fn send(&self, request: Request<Body>) -> Answer {
        Answer::from(self.proxy.router().oneshot(request).await.unwrap()).await
    }

    /// `path` follows `/moxyd`.
    async fn call(&self, method: &str, path: &str, headers: &[(&str, &str)]) -> Answer {
        self.send(request(method, path, headers, "")).await
    }

    async fn get(&self, path: &str, headers: &[(&str, &str)]) -> Answer {
        self.call("GET", path, headers).await
    }

    /// `area` is what follows the bucket: `/users/123`, `/public` or nothing.
    fn upload_path(&self, bucket: &str, area: &str, media: &str) -> String {
        let upload = Upload {
            bucket: bucket.into(),
            scope: scope(area),
            media: match media {
                "files" => MediaType::Files,
                _ => MediaType::Images,
            },
            max_size: None,
        };
        let token = self
            .signer
            .write_token(&upload, HOUR, SystemTime::now())
            .unwrap();
        format!("/{bucket}{area}/{media}?token={token}")
    }

    async fn upload(&self, bucket: &str, area: &str, media: &str, data: &[u8]) -> Answer {
        let path = self.upload_path(bucket, area, media);
        self.send(request("POST", &path, &[], data.to_vec())).await
    }

    /// Returns the path of the object, without a name.
    async fn stored(&self, bucket: &str, area: &str, media: &str, data: &[u8]) -> String {
        let answer = self.upload(bucket, area, media, data).await;
        assert_eq!(answer.status, 201, "{}", answer.text());
        let id = answer.json()["id"].as_str().unwrap().to_owned();
        format!("/{bucket}{area}/{media}/{id}")
    }

    /// The value of a `Cookie` header.
    fn cookie(&self, bucket: &str, area: &str) -> String {
        format!("moxyd_token={}", self.read_token(bucket, area))
    }

    fn read_token(&self, bucket: &str, area: &str) -> String {
        let grant = Grant {
            bucket: bucket.into(),
            scope: scope(area),
        };
        self.signer
            .read_token(&[grant], HOUR, SystemTime::now())
            .unwrap()
    }

    /// The path with a signature. `path` has a name.
    fn sign(&self, path: &str, lifetime: Duration) -> String {
        let public_url = PublicUrl {
            base: "https://media.example.com".into(),
            with_moxyd: false,
        };
        let urls = Urls::new(&[(SAFE, &public_url)]).unwrap();
        let url = urls.parse(&format!("{}{path}", public_url.base)).unwrap();
        let signed = self.signer.sign_url(&url, lifetime, SystemTime::now());
        let signed = signed.unwrap();
        signed.strip_prefix(&public_url.base).unwrap().into()
    }

    /// From now on, every access to the storage fails.
    fn break_storage(&self) {
        faults(&self.core).set(|_, _| Action::Fail);
    }

    fn repair_storage(&self) {
        faults(&self.core).clear();
    }
}

impl Answer {
    async fn from(response: Response) -> Self {
        let (parts, body) = response.into_parts();
        Self {
            status: parts.status,
            headers: parts.headers,
            body: body.collect().await.unwrap().to_bytes().into(),
        }
    }

    fn text(&self) -> String {
        String::from_utf8_lossy(&self.body).into()
    }

    fn json(&self) -> Value {
        serde_json::from_slice(&self.body).unwrap()
    }

    /// All values of a header, joined.
    fn header(&self, name: &str) -> String {
        let values = self.headers.get_all(name).iter();
        let values: Vec<_> = values.map(|value| value.to_str().unwrap()).collect();
        values.join(", ")
    }

    #[track_caller]
    fn assert_error(&self, status: u16, error: &str) {
        assert_eq!(self.status, status, "{}", self.text());
        let json = self.json();
        assert_eq!(json["error"], error);
        assert!(
            json["message"]
                .as_str()
                .is_some_and(|text| !text.is_empty())
        );
        assert_eq!(json.as_object().unwrap().len(), 2);
        assert_eq!(self.header("content-type"), "application/json");
        self.assert_common(true);
    }

    #[track_caller]
    fn assert_common(&self, no_store: bool) {
        assert_eq!(self.header("x-content-type-options"), "nosniff");
        assert_eq!(self.header("referrer-policy"), "no-referrer");
        assert_eq!(self.header("cache-control") == "no-store", no_store);
    }
}

fn request(
    method: &str,
    path: &str,
    headers: &[(&str, &str)],
    body: impl Into<Body>,
) -> Request<Body> {
    let mut request = Request::builder()
        .method(method)
        .uri(format!("/moxyd{path}"));
    for (name, value) in headers {
        request = request.header(*name, *value);
    }
    request.body(body.into()).unwrap()
}

fn scope(area: &str) -> Scope {
    let mut segments = area.split('/').skip(1);
    match segments.next() {
        None => Scope::NoTenant,
        Some(name) => Scope::Tenant {
            name: name.into(),
            param: match segments.next() {
                None => Param::None,
                Some(value) => Param::Exact(value.into()),
            },
        },
    }
}

fn png() -> &'static [u8] {
    include_bytes!("../../../moxyd_image/tests/fixtures/palette.png")
}

fn jpeg() -> &'static [u8] {
    include_bytes!("../../../moxyd_image/tests/fixtures/progressive.jpg")
}

/// Bytes that show where they were.
fn numbers(len: usize) -> Vec<u8> {
    (0..len).map(|i| (i % 251) as u8).collect()
}

#[tokio::test]
async fn invalid_configs() {
    let dir = TempDir::new().unwrap();
    let core = Core::new(core_config(&dir)).unwrap();
    let check = |change: fn(&mut ProxyConfig), expected: &str| {
        let mut config = proxy_config();
        change(&mut config);
        let err = Proxy::new(core.clone(), config).unwrap_err().to_string();
        assert!(err.contains(expected), "{err}");
    };
    check(|c| c.cors = Cors::Origins(vec!["a\nb".into()]), "origin");
    check(
        |c| c.buckets.get_mut(SAFE).unwrap().public_url.base = "https://a/".into(),
        "public_url",
    );
}
