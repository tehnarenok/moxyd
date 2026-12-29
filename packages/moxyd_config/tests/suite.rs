use std::{collections::HashMap, time::Duration};

use moxyd_auth::{MaxLifetime, Op, PublicUrl, Rule, Verifier};
use moxyd_config::{Config, Error};
use moxyd_core::{
    Access, Bucket, CoreLimits, Files, Images, Mode, Parameter, SourceLimit, Tenant, Unknown,
    Variant, Visibility,
};
use moxyd_image::{
    Fit, ImageProcessor, Limits, Output, OutputFormat, SourceFormat, TransformConfig,
};
use moxyd_proxy::{BucketHttp, Caching, Cdn, Cors, ProxyConfig};
use moxyd_storage::{BackendConfig, Storage};
use yaml_serde::Value;

/// The examples are tested as they are documented.
const ROOT_SPEC: &str = include_str!("../../../SPEC.md");

const KEY: &str = "QkJCQkJCQkJCQkJCQkJCQkJCQkJCQkJCQkJCQkJCQkI=";
const SECRET: &str = "AAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh8=";

const DAY: Duration = Duration::from_secs(86_400);

/// The defaults, which are also the values of the full example.
const CACHING: Caching = Caching {
    cdn: Cdn::None,
    max_age: DAY,
};
const LIMITS: CoreLimits = CoreLimits {
    upload_memory: 256 << 20,
    source_memory: 256 << 20,
    file_uploads: 32,
    variant_wait: Duration::from_secs(50),
    max_waiting_variants: 1000,
    upload_idle_timeout: Duration::from_secs(30),
    image_upload_timeout: Duration::from_secs(300),
    image_storage_timeout: Duration::from_secs(60),
};

/// The first has every option, the second is minimal.
fn example(index: usize) -> &'static str {
    ROOT_SPEC
        .split("```yaml\n")
        .nth(index + 1)
        .and_then(|rest| rest.split("```").next())
        .expect("an example in the root spec")
}

fn var(name: &str) -> Option<String> {
    let value = match name {
        "S3_ENDPOINT" => "https://s3.example.com",
        "S3_ACCESS_KEY" => "visible-id",
        "S3_SECRET_KEY" => "visible #secret: 'x'\n- y",
        "MOXYD_KEY_1" => KEY,
        "BACKEND_SECRET" | "APP_SECRET" => SECRET,
        "EMPTY" => "",
        _ => return None,
    };
    Some(value.into())
}

fn parse(text: &str) -> Result<Config, Error> {
    Config::parse(text, var)
}

/// One line per problem.
fn problems(text: &str) -> Vec<String> {
    match parse(text) {
        Ok(_) => vec![],
        Err(err) => err.to_string().lines().map(Into::into).collect(),
    }
}

/// A bucket `b` with these settings, and more at the top level. Has a
/// `public_url` if they do not have one.
fn bucket_with(settings: &str, top: &str) -> String {
    let url = match settings.contains("public_url") || top.contains("public_url") {
        true => "",
        false => "    public_url: { base: https://example.com }\n",
    };
    format!(
        "storages: {{ main: {{ type: fs, path: /data }} }}\n{top}\nbuckets:\n  b:\n    storage: main\n{url}{}",
        indent(settings, 4)
    )
}

fn public_url(base: &str, with_moxyd: bool) -> PublicUrl {
    PublicUrl {
        base: base.into(),
        with_moxyd,
    }
}

fn indent(text: &str, by: usize) -> String {
    let pad = " ".repeat(by);
    text.lines().map(|line| format!("{pad}{line}\n")).collect()
}

/// Paths of the problems.
fn paths(text: &str) -> Vec<String> {
    match parse(text) {
        Ok(_) => vec![],
        Err(err) => err.problems.into_iter().map(|p| p.path).collect(),
    }
}

fn output(transform: &TransformConfig, format: OutputFormat, quality: Option<u8>) -> Output {
    Output {
        transform: transform.clone(),
        format,
        quality,
        tiles: None,
    }
}

fn map<T, const N: usize>(items: [(&str, T); N]) -> HashMap<String, T> {
    items.map(|(name, item)| (name.into(), item)).into()
}

#[test]
fn full_example() {
    use OutputFormat::{Jpeg, Png, Webp};

    let Config { core, proxy } = parse(example(0)).unwrap();

    let small = TransformConfig {
        width: Some(128),
        height: Some(128),
        fit: Some(Fit::Cover),
        ..Default::default()
    };
    let same = TransformConfig::default();
    let others = [
        output(&small, Webp, Some(75)),
        output(&small, Jpeg, Some(80)),
    ];
    let png = [output(&small, Webp, Some(75)), output(&small, Png, None)];
    let optimized = [output(&same, Webp, Some(85)), output(&same, Jpeg, Some(88))];
    let bucket = Bucket {
        require_tenant: false,
        files: Some(Files {
            max_size: 100 << 20,
            allow: Some(vec!["pdf".into(), "zip".into(), "mp4".into()]),
            unknown: Unknown::Deny,
        }),
        images: Some(Images {
            max_size: (20 << 20).into(),
            max_pixels: 50_000_000.into(),
            variants: map([
                (
                    "small",
                    Variant {
                        mode: Mode::DefaultSync,
                        outputs: SourceFormat::ALL
                            .map(|source| match source {
                                SourceFormat::Png => (source, png.to_vec()),
                                _ => (source, others.to_vec()),
                            })
                            .into(),
                    },
                ),
                (
                    "optimized",
                    Variant {
                        mode: Mode::Lazy,
                        outputs: SourceFormat::ALL
                            .map(|source| (source, optimized.to_vec()))
                            .into(),
                    },
                ),
            ]),
        }),
        no_tenant: Access {
            visibility: Visibility::Private,
            ttl: None,
            serve_orig: false,
        },
        tenants: map([
            (
                "users",
                Tenant {
                    parameter: Some(Parameter::new("user_id", "[0-9]{1,20}").unwrap()),
                    access: Access {
                        visibility: Visibility::Private,
                        ttl: Some(90 * DAY),
                        serve_orig: true,
                    },
                },
            ),
            (
                "public",
                Tenant {
                    parameter: None,
                    access: Access {
                        visibility: Visibility::Public,
                        ttl: None,
                        serve_orig: false,
                    },
                },
            ),
        ]),
    };
    assert_eq!(core.buckets, map([("my-bucket", bucket)]));
    assert_eq!(core.limits, LIMITS);
    assert_eq!(
        core.image_limits,
        Limits {
            max_jobs: 4,
            max_job_threads: Some(2),
            max_memory: 1 << 30,
            max_job_memory: Some(512 << 20),
            max_queue: 16,
            queue_timeout: Duration::from_secs(30),
        }
    );

    let [issuer] = core.issuers.as_slice() else {
        panic!("one issuer");
    };
    assert_eq!(issuer.name, "backend");
    assert_eq!(issuer.keys[0].id, "backend-1");
    assert_eq!(*issuer.keys[0].secret.to_base64(), SECRET);
    assert_eq!(issuer.max_lifetime, MaxLifetime::default());
    assert_eq!(
        issuer.allow,
        [Rule {
            bucket: "my-bucket".into(),
            no_tenant: true,
            tenants: vec!["users".into()],
            any_param: false,
            ops: vec![Op::Read, Op::ReadUrl, Op::Write],
        }]
    );

    let BackendConfig::S3(s3) = &core.storage.storages["my-storage"] else {
        panic!("S3");
    };
    assert_eq!(core.storage.storages.len(), 1);
    assert_eq!(s3.endpoint, var("S3_ENDPOINT"));
    assert_eq!(s3.region, None);
    assert_eq!(s3.bucket, "media");
    assert_eq!(Some(&s3.access_key), var("S3_ACCESS_KEY").as_ref());
    assert_eq!(Some(&s3.secret_key), var("S3_SECRET_KEY").as_ref());
    assert_eq!(s3.prefix.as_deref(), Some("prod"));
    let encryption = core.storage.encryption.as_ref().unwrap();
    assert_eq!((encryption.active_key, encryption.keys[0].id), (1, 1));
    assert_eq!(core.storage.buckets.len(), 1);
    let storage = &core.storage.buckets["my-bucket"];
    assert_eq!(storage.storage, "my-storage");
    assert!(storage.encryption && !storage.allow_plaintext);

    assert_eq!(
        proxy,
        ProxyConfig {
            listen: "0.0.0.0:8080".parse().unwrap(),
            cookie: "moxyd_token".into(),
            cors: Cors::Origins(vec!["https://app.example.com".into()]),
            response_idle_timeout: Duration::from_secs(30),
            shutdown_timeout: Duration::from_secs(30),
            buckets: map([(
                "my-bucket",
                BucketHttp {
                    public_url: public_url("https://my-bucket.example.com", true),
                    cors: Cors::Origins(vec!["https://admin.example.com".into()]),
                    session: false,
                    no_tenant: CACHING,
                    tenants: map([("users", CACHING), ("public", CACHING)]),
                }
            )]),
        }
    );

    // The constructors accept it too.
    Storage::new(core.storage).unwrap();
    Verifier::new(core.issuers).unwrap();
    ImageProcessor::new(core.image_limits).unwrap();
}

#[test]
fn minimal_example() {
    let Config { core, proxy } = parse(example(1)).unwrap();

    let preview = TransformConfig {
        width: Some(512),
        height: Some(512),
        fit: Some(Fit::Inside),
        ..Default::default()
    };
    let default = OutputFormat::Jpeg.default_quality();
    assert!(default.is_some());
    let bucket = Bucket {
        require_tenant: false,
        files: Some(Files {
            max_size: 100 << 20,
            allow: None,
            unknown: Unknown::Allow,
        }),
        images: Some(Images {
            max_size: (20 << 20).into(),
            max_pixels: 50_000_000.into(),
            variants: map([(
                "preview",
                Variant {
                    mode: Mode::DefaultSync,
                    outputs: SourceFormat::ALL
                        .map(|source| (source, vec![output(&preview, OutputFormat::Jpeg, default)]))
                        .into(),
                },
            )]),
        }),
        no_tenant: Access {
            visibility: Visibility::Private,
            ttl: None,
            serve_orig: true,
        },
        tenants: HashMap::new(),
    };
    assert_eq!(core.buckets, map([("family", bucket)]));
    assert_eq!(core.image_limits, Limits::default());
    assert_eq!(core.limits, LIMITS);
    assert_eq!(
        core.issuers[0].allow[0].ops,
        [Op::Read, Op::ReadUrl, Op::Write]
    );
    assert!(
        matches!(&core.storage.storages["main"], BackendConfig::Fs(fs) if fs.path == *"/data" && fs.prefix.is_none())
    );
    assert!(core.storage.buckets["family"].encryption);

    assert_eq!(
        proxy,
        ProxyConfig {
            listen: "0.0.0.0:8080".parse().unwrap(),
            cookie: "moxyd_token".into(),
            cors: Cors::None,
            response_idle_timeout: Duration::from_secs(30),
            shutdown_timeout: Duration::from_secs(30),
            buckets: map([(
                "family",
                BucketHttp {
                    public_url: public_url("https://media.example.com", true),
                    cors: Cors::None,
                    session: false,
                    no_tenant: CACHING,
                    tenants: HashMap::new(),
                }
            )]),
        }
    );
}

/// Settings of the bucket and of its tenant `t`.
fn inherit(bucket: &str, tenant: &str) -> Config {
    let settings = format!(
        "files: {{ enabled: true }}\n{bucket}\ntenants:\n  t: {{ {tenant} }}\n  plain: {{}}"
    );
    parse(&bucket_with(&settings, "")).unwrap()
}

#[test]
fn tenants_inherit() {
    let images = |serve_orig: &str| {
        format!(
            "images: {{ enabled: true, variants: {{ v: {{ mode: lazy, formats: {{ '*': [jpeg] }} }} }}, {serve_orig} }}"
        )
    };
    let visibility = |c: &Config, t: &str| c.core.buckets["b"].tenants[t].access.visibility;
    for (bucket, tenant, plain, t) in [
        ("", "", Visibility::Private, Visibility::Private),
        (
            "",
            "access: public",
            Visibility::Private,
            Visibility::Public,
        ),
        ("access: public", "", Visibility::Public, Visibility::Public),
        (
            "access: public",
            "access: private",
            Visibility::Public,
            Visibility::Private,
        ),
    ] {
        let config = inherit(bucket, tenant);
        assert_eq!(visibility(&config, "t"), t, "{bucket}, {tenant}");
        assert_eq!(visibility(&config, "plain"), plain, "{bucket}, {tenant}");
        assert_eq!(config.core.buckets["b"].no_tenant.visibility, plain);
    }

    let ttl = |c: &Config, t: &str| c.core.buckets["b"].tenants[t].access.ttl;
    for (bucket, tenant, plain, t) in [
        ("", "", None, None),
        ("", "ttl: 1d", None, Some(DAY)),
        ("ttl: 30d", "", Some(30 * DAY), Some(30 * DAY)),
        ("ttl: 30d", "ttl: 1d", Some(30 * DAY), Some(DAY)),
        ("ttl: 30d", "ttl: never", Some(30 * DAY), None),
    ] {
        let config = inherit(bucket, tenant);
        assert_eq!(ttl(&config, "t"), t, "{bucket}, {tenant}");
        assert_eq!(ttl(&config, "plain"), plain, "{bucket}, {tenant}");
        assert_eq!(config.core.buckets["b"].no_tenant.ttl, plain);
    }

    let cdn = |c: &Config, t: &str| c.proxy.buckets["b"].tenants[t].cdn;
    for (bucket, tenant, plain, t) in [
        ("", "", Cdn::None, Cdn::None),
        ("", "cdn: revalidate", Cdn::None, Cdn::Revalidate),
        ("cdn: revalidate", "", Cdn::Revalidate, Cdn::Revalidate),
        ("cdn: revalidate", "cdn: none", Cdn::Revalidate, Cdn::None),
    ] {
        let config = inherit(bucket, tenant);
        assert_eq!(cdn(&config, "t"), t, "{bucket}, {tenant}");
        assert_eq!(cdn(&config, "plain"), plain, "{bucket}, {tenant}");
        assert_eq!(config.proxy.buckets["b"].no_tenant.cdn, plain);
    }

    let max_age = |c: &Config, t: &str| c.proxy.buckets["b"].tenants[t].max_age;
    for (bucket, tenant, plain, t) in [
        ("", "", DAY, DAY),
        ("", "max_age: 2d", DAY, 2 * DAY),
        ("max_age: 3d", "", 3 * DAY, 3 * DAY),
        ("max_age: 3d", "max_age: 2d", 3 * DAY, 2 * DAY),
        // Allowed, and not the same as "not set".
        ("max_age: 3d", "max_age: 0s", 3 * DAY, Duration::ZERO),
    ] {
        let config = inherit(bucket, tenant);
        assert_eq!(max_age(&config, "t"), t, "{bucket}, {tenant}");
        assert_eq!(max_age(&config, "plain"), plain, "{bucket}, {tenant}");
        assert_eq!(config.proxy.buckets["b"].no_tenant.max_age, plain);
    }

    let serve = |c: &Config, t: &str| c.core.buckets["b"].tenants[t].access.serve_orig;
    for (bucket, tenant, plain, t) in [
        ("", "", false, false),
        ("", "images: { serve_orig: true }", false, true),
        ("serve_orig: true", "", true, true),
        ("serve_orig: true", "images: {}", true, true),
        (
            "serve_orig: true",
            "images: { serve_orig: false }",
            true,
            false,
        ),
    ] {
        let config = inherit(&images(bucket), tenant);
        assert_eq!(serve(&config, "t"), t, "{bucket}, {tenant}");
        assert_eq!(serve(&config, "plain"), plain, "{bucket}, {tenant}");
        assert_eq!(config.core.buckets["b"].no_tenant.serve_orig, plain);
    }
}

#[test]
fn buckets_inherit_from_the_server() {
    let files = "files: { enabled: true }\n";
    let http = |bucket: &str, server: &str| {
        let config = parse(&bucket_with(&format!("{files}{bucket}"), server)).unwrap();
        (config.proxy.buckets["b"].clone(), config.proxy.cors)
    };

    let list = |origin: &str| Cors::Origins(vec![origin.into()]);
    let server = "server: { cors: { origins: [https://s.com] } }";
    for (bucket, server, expected, unknown) in [
        ("", "", Cors::None, Cors::None),
        ("", server, list("https://s.com"), list("https://s.com")),
        (
            "cors: { origins: [https://b.com] }",
            "",
            list("https://b.com"),
            Cors::None,
        ),
        // Replaced, not merged.
        (
            "cors: { origins: [https://b.com] }",
            server,
            list("https://b.com"),
            list("https://s.com"),
        ),
        (
            "cors: { origins: [] }",
            server,
            Cors::None,
            list("https://s.com"),
        ),
        (
            "cors: { origins: ['*'] }",
            server,
            Cors::Any,
            list("https://s.com"),
        ),
    ] {
        let (bucket_http, server_cors) = http(bucket, server);
        assert_eq!(bucket_http.cors, expected, "{bucket}, {server}");
        assert_eq!(server_cors, unknown, "{bucket}, {server}");
    }

    let own = "public_url: { base: https://b.com }";
    let server = "server: { public_url: { base: https://s.com/x, with_moxyd: false } }";
    for (bucket, server, expected) in [
        ("", server, public_url("https://s.com/x", false)),
        (own, "", public_url("https://b.com", true)),
        // Replaced as a whole, so `with_moxyd` is not the one of the server.
        (own, server, public_url("https://b.com", true)),
        (
            "public_url: { base: https://b.com, with_moxyd: false }",
            "server: { public_url: { base: https://s.com } }",
            public_url("https://b.com", false),
        ),
    ] {
        let found = http(bucket, server).0.public_url;
        assert_eq!(found, expected, "{bucket}, {server}");
    }
}

fn variant_of(config: &Config) -> &Variant {
    &config.core.buckets["b"].images.as_ref().unwrap().variants["v"]
}

fn variant_config(images: &str, variant: &str) -> String {
    bucket_with(
        &format!(
            "images:\n  enabled: true\n  {images}\n  variants:\n    v: {{ mode: sync, {variant} }}"
        ),
        "",
    )
}

/// For each format on its own.
#[test]
fn quality_is_inherited() {
    let jpeg = OutputFormat::Jpeg.default_quality();
    let webp = OutputFormat::Webp.default_quality();
    for (bucket, variant, expected) in [
        ("", "", [jpeg, webp]),
        ("quality: { jpeg: 11 }", "", [Some(11), webp]),
        ("", "quality: { webp: 22 }", [jpeg, Some(22)]),
        (
            "quality: { jpeg: 11, webp: 12 }",
            "quality: { webp: 22 }",
            [Some(11), Some(22)],
        ),
    ] {
        let variant = format!("formats: {{ '*': [jpeg, webp, png] }}, {variant}");
        let config = parse(&variant_config(bucket, &variant)).unwrap();
        for outputs in variant_of(&config).outputs.values() {
            let quality: Vec<_> = outputs.iter().map(|output| output.quality).collect();
            assert_eq!(quality, [expected[0], expected[1], None]);
            // Only in one place.
            assert_eq!(outputs[0].transform, TransformConfig::default());
        }
    }
}

#[test]
fn formats() {
    use OutputFormat::{Jpeg, Png, Webp};

    let outputs = |formats: &str| {
        let config = parse(&variant_config("", &format!("formats: {{ {formats} }}"))).unwrap();
        SourceFormat::ALL.map(|source| {
            let outputs = &variant_of(&config).outputs[&source];
            outputs
                .iter()
                .map(|output| output.format)
                .collect::<Vec<_>>()
        })
    };

    let rest = vec![Webp, Jpeg];
    assert_eq!(
        outputs("'*': [webp, jpeg]"),
        std::array::from_fn(|_| rest.clone())
    );
    // In the order of `SourceFormat::ALL`.
    assert_eq!(
        outputs("'*': [webp, jpeg], png: [png], heic: [jpeg]"),
        [
            rest.clone(),
            vec![Png],
            rest.clone(),
            rest.clone(),
            vec![Jpeg],
            rest
        ]
    );
    assert_eq!(
        outputs("jpeg: [jpeg], png: [png], gif: [png], webp: [webp], heic: [jpeg], tiff: [webp]"),
        [
            vec![Jpeg],
            vec![Png],
            vec![Png],
            vec![Webp],
            vec![Jpeg],
            vec![Webp]
        ]
    );

    let path = "buckets.b.images.variants.v.formats";
    for (formats, problem) in [
        (
            "png: [png], gif: [png]",
            format!("{path}: nothing for `jpeg`, `webp`, `heic`, `tiff`, add them or `\"*\"`"),
        ),
        (
            "'*': []",
            format!("{path}.*: must have at least one format"),
        ),
        (
            "'*': [jpeg], png: [png, webp, png]",
            format!("{path}.png: a format is repeated"),
        ),
        (
            "'*': [gif]",
            format!("{path}.*[0]: unknown variant `gif`, expected one of `jpeg`, `png`, `webp`"),
        ),
    ] {
        let config = variant_config("", &format!("formats: {{ {formats} }}"));
        assert_eq!(problems(&config), [problem], "{formats}");
    }
    let svg = variant_config("", "formats: { '*': [jpeg], svg: [png] }");
    assert!(problems(&svg)[0].contains("unknown variant `svg`"));
}

#[test]
fn limits_of_images() {
    let limits = |settings: &str| {
        let text = bucket_with(
            &format!("images: {{ enabled: true, serve_orig: true, {settings} }}"),
            "",
        );
        let config = parse(&text).unwrap();
        let images = config.core.buckets["b"].images.clone().unwrap();
        (images.max_size, images.max_pixels)
    };
    let (size, pixels) = (20 << 20, 50_000_000);
    let png = |png, others| {
        SourceLimit::new(move |format| match format {
            SourceFormat::Png => png,
            _ => others,
        })
    };
    for (settings, expected) in [
        ("", (size.into(), pixels.into())),
        ("max_size: 1KiB, max_pixels: 5", (1024.into(), 5.into())),
        // What is not listed is `*`, or else the default.
        (
            "max_size: { png: 1KiB, '*': 7 }, max_pixels: { png: 5 }",
            (png(1024, 7), png(5, pixels)),
        ),
        (
            "max_size: { png: 1KiB }, max_pixels: { '*': 5 }",
            (png(1024, size), 5.into()),
        ),
    ] {
        assert_eq!(limits(settings), expected, "{settings}");
    }

    for (settings, problem) in [
        (
            "max_size: { png: 0, '*': 1 }",
            "buckets.b.images.max_size.png: must be above 0",
        ),
        (
            "max_pixels: { '*': 0 }",
            "buckets.b.images.max_pixels.*: must be above 0",
        ),
        (
            "max_size: { png: 1MB }",
            "buckets.b.images.max_size.png: invalid value: string \"1MB\", \
             expected a size such as `512MiB`, or a number of bytes",
        ),
        (
            "max_pixels: { png: 1M }",
            "buckets.b.images.max_pixels.png: invalid type: string \"1M\", \
             expected a non-negative whole number",
        ),
        (
            "max_size: true",
            "buckets.b.images.max_size: invalid type: boolean `true`, \
             expected a size such as `512MiB`, or one for each format",
        ),
    ] {
        let text = format!("images: {{ enabled: true, serve_orig: true, {settings} }}");
        assert_eq!(problems(&bucket_with(&text, "")), [problem], "{settings}");
    }
    let svg = "images: { enabled: true, max_size: { svg: 1 } }";
    assert!(problems(&bucket_with(svg, ""))[0].contains("unknown variant `svg`"));
}

#[test]
fn tiles() {
    let formats = "formats: { '*': [webp, jpeg] }";
    let config = variant_config("", &format!("tiles: 512, width: 8000, {formats}"));
    let config = parse(&config).unwrap();
    for output in variant_of(&config).outputs.values().flatten() {
        assert_eq!(output.tiles, Some(512));
        assert_eq!(output.transform.width, Some(8000));
        assert_eq!(output.quality, output.format.default_quality());
    }

    for (settings, problem) in [
        ("tiles: 100", "`tiles` must be from 128 to 1024, not 100"),
        ("tiles: 1025", "`tiles` must be from 128 to 1024, not 1025"),
        (
            "tiles: 512, width: 800, aspect: '1:1'",
            "`aspect` cannot be used together with `tiles`",
        ),
        (
            "tiles: 512, width: 800, height: 800, fit: inside",
            "`fit` cannot be used together with `tiles`",
        ),
        (
            "position: top, width: 800, height: 800, tiles: 512",
            "`position` cannot be used together with `tiles`",
        ),
        (
            "tiles: 512, width: 800, enlarge: false",
            "`enlarge` cannot be used together with `tiles`",
        ),
    ] {
        let config = variant_config("", &format!("{settings}, {formats}"));
        let expected = format!("buckets.b.images.variants.v: invalid image config: {problem}");
        assert_eq!(problems(&config), [expected], "{settings}");
    }
}

/// Copies the tree and changes one value in it.
type Change<'a> = dyn Fn(&dyn Fn(&mut Value)) -> Value + 'a;

/// Calls `visit` with every value of the tree. It gets a copy of the whole tree
/// in which it can change this one value.
fn for_each_value(tree: &Value, visit: &mut dyn FnMut(&str, &Change)) {
    fn walk(
        root: &Value,
        value: &Value,
        steps: &mut Vec<Value>,
        visit: &mut dyn FnMut(&str, &Change),
    ) {
        let name = format!("{steps:?}");
        visit(&name, &|change| {
            let mut root = root.clone();
            let mut value = &mut root;
            for step in steps.iter() {
                value = match step.as_u64() {
                    Some(i) => &mut value[i as usize],
                    None => &mut value[step.as_str().unwrap()],
                };
            }
            change(value);
            root
        });

        let children: Vec<(Value, &Value)> = match value {
            Value::Mapping(map) => map
                .iter()
                .map(|(key, value)| (key.clone(), value))
                .collect(),
            Value::Sequence(items) => items
                .iter()
                .enumerate()
                .map(|(i, item)| (Value::from(i), item))
                .collect(),
            _ => vec![],
        };
        for (step, child) in children {
            steps.push(step);
            walk(root, child, steps, visit);
            steps.pop();
        }
    }
    walk(tree, tree, &mut vec![], visit);
}

/// The full example, and what it does not show.
fn every_option() -> Value {
    let mut tree: Value = yaml_serde::from_str(example(0)).unwrap();
    tree["storages"]["my-storage"]["region"] = "eu".into();
    tree["storages"]["local"] =
        yaml_serde::from_str("{ type: fs, path: /data, prefix: p }").unwrap();
    let bucket = &mut tree["buckets"]["my-bucket"];
    bucket["allow_plaintext"] = true.into();
    bucket["tenants"]["users"]["cdn"] = "revalidate".into();
    bucket["tenants"]["users"]["max_age"] = "0s".into();
    bucket["images"]["variants"]["banner"] = yaml_serde::from_str(
        "{ width: 800, aspect: '16:9', fit: cover, position: top, background: '#ffffff', \
         enlarge: true, mode: sync, formats: { '*': [jpeg] } }",
    )
    .unwrap();
    bucket["images"]["variants"]["zoom"] =
        yaml_serde::from_str("{ tiles: 512, width: 8000, mode: lazy, formats: { '*': [webp] } }")
            .unwrap();
    bucket["images"]["max_size"] = yaml_serde::from_str("{ png: 30MiB, '*': 10MiB }").unwrap();
    bucket["images"]["max_pixels"] = yaml_serde::from_str("{ png: 1000 }").unwrap();
    parse(&yaml_serde::to_string(&tree).unwrap()).unwrap();
    tree
}

#[test]
fn typos_at_every_level() {
    let mut maps = 0;
    for_each_value(&every_option(), &mut |name, change| {
        // Not every value is a map.
        let is_map = std::cell::Cell::new(false);
        let tree = change(&|value| {
            if let Value::Mapping(map) = value {
                is_map.set(true);
                map.insert("typo".into(), 1.into());
            }
        });
        if is_map.get() {
            maps += 1;
            let err = parse(&yaml_serde::to_string(&tree).unwrap()).expect_err(name);
            let [problem] = err.problems.as_slice() else {
                panic!("{name}: {err}");
            };
            assert!(problem.to_string().contains("typo"), "{name}: {err}");
        }
    });
    assert!(maps > 30, "{maps}");
}

#[test]
fn null_in_place_of_every_value() {
    let mut values = 0;
    for_each_value(&every_option(), &mut |name, change| {
        let tree = change(&|value| *value = Value::Null);
        assert!(
            parse(&yaml_serde::to_string(&tree).unwrap()).is_err(),
            "{name}"
        );
        values += 1;
    });
    assert!(values > 100, "{values}");

    let config = bucket_with(
        "files: { enabled: true }\nttl:\naccess: ~\ntenants:\n  t:",
        "",
    );
    assert_eq!(
        paths(&config),
        ["buckets.b.ttl", "buckets.b.access", "buckets.b.tenants.t"]
    );
}

#[test]
fn variables() {
    let all = bucket_with(
        "files: { enabled: true, max_size: '${SIZE}', allow: ['${A}', 'x-${A}-${A}'] }\nttl: ${TTL}",
        "",
    );
    let value = |name: &str| match name {
        "SIZE" => Some("1048576".to_owned()),
        "TTL" => Some("30d".to_owned()),
        "A" => Some("a: [b] # ${SIZE}".to_owned()),
        _ => None,
    };
    let bucket = &Config::parse(&all, value).unwrap().core.buckets["b"];
    assert_eq!(bucket.no_tenant.ttl, Some(30 * DAY));
    let files = bucket.files.as_ref().unwrap();
    assert_eq!(files.max_size, 1 << 20);
    let a = "a: [b] # ${SIZE}";
    assert_eq!(files.allow, Some(vec![a.into(), format!("x-{a}-{a}")]));

    // All at once, with their paths.
    let err = Config::parse(&all, |name| (name == "SIZE").then(String::new)).unwrap_err();
    let lines: Vec<_> = err.to_string().lines().map(str::to_owned).collect();
    assert_eq!(
        lines,
        [
            "buckets.b.files.max_size: the variable `SIZE` is empty",
            "buckets.b.files.allow[0]: the variable `A` is not set",
            "buckets.b.files.allow[1]: the variable `A` is not set",
            "buckets.b.files.allow[1]: the variable `A` is not set",
            "buckets.b.ttl: the variable `TTL` is not set",
        ]
    );

    // Numbers and booleans cannot use them, and keys are not expanded.
    let text = bucket_with("files: { enabled: '${T}' }", "");
    let err = Config::parse(&text, |_| Some("true".into())).unwrap_err();
    assert_eq!(err.problems[0].path, "buckets.b.files.enabled");
    assert!(Config::parse("${T}: 1", |_| Some("buckets".into())).is_err());
}

#[test]
fn yaml() {
    for (text, problem) in [
        ("", "the config is empty"),
        ("# nothing", "the config is empty"),
        ("a:\n  b: [", "line 3, column 1: "),
        ("a: 1\n---\nb: 2", "more than one document"),
        ("a: 1\nb: 2\na: 3", "a: is set more than once"),
        (
            "a:\n  b:\n    c: 1\n    c: 2",
            "a.b.c: is set more than once",
        ),
        ("a: { <<: { b: 1 } }", "a.<<: merge keys are not supported"),
        ("a: !b c", "a: YAML tags are not supported"),
        ("a: { 1: b }", "a: every key must be text"),
        ("- a", "invalid type: sequence"),
        ("buckets: {}", "missing field `storages`"),
        ("storages: {}", "missing field `buckets`"),
    ] {
        let found = problems(text);
        assert_eq!(found.len(), 1, "{text}: {found:?}");
        assert!(found[0].contains(problem), "{text}: {found:?}");
    }

    // YAML 1.2: only `true` and `false` are booleans. Anchors work.
    let no = bucket_with("files: { enabled: no }", "");
    assert_eq!(paths(&no), ["buckets.b.files.enabled"]);
    let anchors = bucket_with(
        "files: { enabled: true }\ntenants:\n  a: &a { ttl: 1d }\n  c: *a",
        "",
    );
    let tenants = &parse(&anchors).unwrap().core.buckets["b"].tenants;
    assert_eq!(tenants["a"], tenants["c"]);
    assert_eq!(tenants["c"].access.ttl, Some(DAY));
}

#[test]
fn types_have_paths() {
    let variants =
        "images: { enabled: true, variants: { v: { mode: lazy, formats: { '*': [jpeg] }, ";
    for (settings, problem) in [
        (
            "access: pubic",
            "buckets.b.access: unknown variant `pubic`, expected `private` or `public`",
        ),
        (
            "encrypton: true",
            "buckets.b.encrypton: unknown field `encrypton`",
        ),
        (
            "ttl: 30",
            "buckets.b.ttl: invalid type: integer `30`, expected a duration such as `90d`, or `never`",
        ),
        ("ttl: 1y", "buckets.b.ttl: invalid value"),
        (
            "files: { max_size: 1 }",
            "buckets.b.files: missing field `enabled`",
        ),
        (
            "files: { enabled: true, max_size: 1MB }",
            "buckets.b.files.max_size: invalid value",
        ),
        (
            "tenants: { t: { cors: { origins: [] } } }",
            "buckets.b.tenants.t.cors: unknown field `cors`",
        ),
        (
            &format!("{variants} widht: 1 }} }} }}"),
            "buckets.b.images.variants.v: unknown field `widht`",
        ),
        (
            &format!("{variants} width: a }} }} }}"),
            "buckets.b.images.variants.v.width: invalid type",
        ),
        (
            &format!("{variants} width: 0 }} }} }}"),
            "buckets.b.images.variants.v: invalid image config: a side",
        ),
        (
            "images: { enabled: true, variants: { v: { formats: { '*': [jpeg] } } } }",
            "buckets.b.images.variants.v: missing field `mode`",
        ),
        (
            "images: { enabled: true, variants: { v: { mode: lazy } } }",
            "buckets.b.images.variants.v: missing field `formats`",
        ),
        (
            "images: { enabled: true, variants: { v: { mode: eager } } }",
            "buckets.b.images.variants.v.mode: unknown variant `eager`",
        ),
    ] {
        let found = problems(&bucket_with(settings, ""));
        assert_eq!(found.len(), 1, "{settings}: {found:?}");
        assert!(found[0].starts_with(problem), "{settings}: {found:?}");
    }

    for (storage, problem) in [
        ("a", "storages.s: must have settings"),
        ("{ path: /a }", "storages.s: missing field `type`"),
        (
            "{ type: ftp }",
            "storages.s.type: unknown variant `ftp`, expected `s3` or `fs`",
        ),
        ("{ type: fs }", "storages.s: missing field `path`"),
        (
            "{ type: fs, path: /a, bucket: b }",
            "storages.s.bucket: unknown field `bucket`",
        ),
        (
            "{ type: s3, regoin: eu }",
            "storages.s.regoin: unknown field `regoin`",
        ),
    ] {
        let found = problems(&format!("storages: {{ s: {storage} }}\nbuckets: {{}}"));
        assert_eq!(found.len(), 1, "{storage}: {found:?}");
        assert!(found[0].starts_with(problem), "{storage}: {found:?}");
    }
}

#[test]
fn checks() {
    let files = "files: { enabled: true }";
    let issuer = |rule: &str| {
        format!(
            "issuers: {{ app: {{ keys: [{{ id: a, secret: '{SECRET}' }}], allow: [{{ {rule}, ops: [read] }}] }} }}"
        )
    };
    let no_bucket = issuer("bucket: famly, no_tenant: true");
    let no_tenant = issuer("bucket: b, no_tenant: true, tenants: [t, usres, _default]");

    let valid = issuer("bucket: b, no_tenant: true");
    let delete = valid.replace("[read]", "[read, delete]");
    // Also if it is the default.
    let delete_lifetime = valid.replace("allow:", "max_lifetime: { delete: 5m }, allow:");

    // Settings of the bucket, the top level, and the path of the only problem.
    let cases: &[(&str, &str, &str, &str)] = &[
        // Names
        (files, "server: { cookie: a b }", "server.cookie", "cookie"),
        (
            "files: { enabled: true }\ntenants: { _default: {} }",
            "",
            "buckets.b.tenants._default",
            "invalid name",
        ),
        (
            "files: { enabled: true }\ntenants: { A: {} }",
            "",
            "buckets.b.tenants.A",
            "invalid name",
        ),
        (
            "images: { enabled: true, variants: { _orig: { mode: lazy, formats: { '*': [jpeg] } } } }",
            "",
            "buckets.b.images.variants._orig",
            "invalid name",
        ),
        // Buckets
        ("", "", "buckets.b", "must be enabled"),
        (
            "files: { enabled: false }\nimages: { enabled: false }",
            "",
            "buckets.b",
            "must be enabled",
        ),
        (
            "files: { enabled: true, max_size: 0 }",
            "",
            "buckets.b.files.max_size",
            "above 0",
        ),
        (
            "images: { enabled: true, serve_orig: true, max_size: 0B }",
            "",
            "buckets.b.images.max_size",
            "above 0",
        ),
        (
            "images: { enabled: true, serve_orig: true, max_pixels: 0 }",
            "",
            "buckets.b.images.max_pixels",
            "above 0",
        ),
        (
            "images: { enabled: true, serve_orig: true, quality: { jpeg: 101 } }",
            "",
            "buckets.b.images.quality",
            "from 1 to 100",
        ),
        (
            "files: { enabled: true }\nttl: 0s",
            "",
            "buckets.b.ttl",
            "above 0",
        ),
        (
            "files: { enabled: true }\ntenants: { t: { ttl: 0d } }",
            "",
            "buckets.b.tenants.t.ttl",
            "above 0",
        ),
        (
            "files: { enabled: true }\nallow_plaintext: true",
            "",
            "buckets.b.allow_plaintext",
            "encryption: true",
        ),
        (
            "files: { enabled: true }\npublic_url: { base: https://a.com/ }",
            "",
            "buckets.b.public_url",
            "trailing slash",
        ),
        (
            "files: { enabled: true }\npublic_url: { base: /media }",
            "",
            "buckets.b.public_url",
            "not a full http(s) URL",
        ),
        (
            "files: { enabled: true }\npublic_url: { base: https://a.com/moxyd }",
            "",
            "buckets.b.public_url",
            "`with_moxyd`",
        ),
        (
            "files: { enabled: true }\npublic_url: { with_moxyd: false }",
            "server: { public_url: { base: https://a.com } }",
            "buckets.b.public_url",
            "missing field `base`",
        ),
        // No longer an option.
        (
            files,
            "server: { prefix: media }",
            "server.prefix",
            "unknown field",
        ),
        // Reported once, not for every bucket.
        (
            files,
            "server: { public_url: { base: ftp://a.com } }",
            "server.public_url",
            "not a full http(s) URL",
        ),
        (
            "files: { enabled: true }\npublic_url: { base: https://b.com }",
            "server: { public_url: { base: a } }",
            "server.public_url",
            "not a full http(s) URL",
        ),
        (
            "files: { enabled: true }\ncors: { origins: [https://a.com] }\nsession: true",
            "",
            "buckets.b.session",
            "not implemented yet",
        ),
        (
            "files: { enabled: true }\nrequire_tenant: true",
            "",
            "buckets.b.require_tenant",
            "at least one tenant",
        ),
        (
            "files: { enabled: true, allow: [] }",
            "",
            "buckets.b.files.allow",
            "at least one type",
        ),
        (
            "images: { enabled: true }",
            "",
            "buckets.b.images",
            "never be read",
        ),
        (
            "images: { enabled: true }\ntenants: { t: { images: { serve_orig: false } } }",
            "",
            "buckets.b.images",
            "never be read",
        ),
        // Origins
        (
            files,
            "server: { cors: { origins: ['*'] } }",
            "server.cors.origins[0]",
            "only in a bucket",
        ),
        (
            files,
            "server: { cors: { origins: [https://a.com/] } }",
            "server.cors.origins[0]",
            "without a path",
        ),
        (
            "files: { enabled: true }\ncors: { origins: [https://a.com, '*'] }",
            "",
            "buckets.b.cors.origins[1]",
            "only alone",
        ),
        (
            "files: { enabled: true }\ncors: { origins: [https://a.com, https://a.com] }",
            "",
            "buckets.b.cors.origins[1]",
            "repeated",
        ),
        // Tenants
        (
            "files: { enabled: true }\ntenants: { t: { parameter: { name: id, pattern: 'a)|(b' } } }",
            "",
            "buckets.b.tenants.t.parameter.pattern",
            "invalid regular expression",
        ),
        (
            "files: { enabled: true }\ntenants: { t: { images: { serve_orig: true } } }",
            "",
            "buckets.b.tenants.t.images.serve_orig",
            "not enabled",
        ),
        // Issuers
        (
            files,
            &delete,
            "issuers.app.allow[0].ops[1]",
            "not implemented yet",
        ),
        (
            files,
            &delete_lifetime,
            "issuers.app.max_lifetime.delete",
            "not implemented yet",
        ),
        (
            files,
            &no_bucket,
            "issuers.app.allow[0].bucket",
            "there is no bucket `famly`",
        ),
    ];
    for (settings, top, path, message) in cases {
        let err = parse(&bucket_with(settings, top)).expect_err(path);
        let [problem] = err.problems.as_slice() else {
            panic!("{path}: {err}");
        };
        assert_eq!(problem.path, *path);
        assert!(problem.message.contains(message), "{problem}");
    }

    let config = bucket_with("files: { enabled: true }\ntenants: { t: {} }", &no_tenant);
    assert_eq!(
        paths(&config),
        [
            "issuers.app.allow[0].tenants[1]",
            "issuers.app.allow[0].tenants[2]"
        ]
    );

    for valid in [
        "images: { enabled: true, serve_orig: true }",
        "images: { enabled: true }\ntenants: { t: { images: { serve_orig: true } } }",
        "files: { enabled: true }\nimages: { enabled: false }",
        "files: { enabled: true }\nrequire_tenant: true\ntenants: { t: {} }",
    ] {
        let found = problems(&bucket_with(valid, ""));
        assert!(found.is_empty(), "{valid}: {found:?}");
    }

    for cors in ["", "cors: { origins: [] }", "cors: { origins: ['*'] }"] {
        let config = bucket_with(&format!("{files}\nsession: true\n{cors}"), "");
        let found = problems(&config);
        assert_eq!(found.len(), 2, "{found:?}");
        assert!(found[1].contains("exact origin"), "{found:?}");
    }

    assert_eq!(paths("storages: {}\nbuckets: {}"), ["buckets"]);
    assert_eq!(
        paths(
            "storages: { a: { type: fs, path: /data } }\nbuckets: { B: { storage: a, public_url: { base: https://a.com }, files: { enabled: true } } }"
        ),
        ["buckets.B"]
    );
}

/// Values other than the defaults, which the examples do not show.
#[test]
fn top_level_options() {
    let top = "server: { listen: '[::1]:1', cookie: c, response_idle_timeout: 1s, shutdown_timeout: 2s }\n\
               limits: { upload_memory: 2KiB, source_memory: 1KiB, file_uploads: 3, variant_wait: 6s, max_waiting_variants: 7, upload_idle_timeout: 3s, image_upload_timeout: 4s, image_storage_timeout: 500ms }";
    let Config { core, proxy } = parse(&bucket_with("files: { enabled: true }", top)).unwrap();

    assert_eq!(proxy.listen, "[::1]:1".parse().unwrap());
    assert_eq!(proxy.cookie, "c");
    assert_eq!(proxy.response_idle_timeout, Duration::from_secs(1));
    assert_eq!(proxy.shutdown_timeout, Duration::from_secs(2));
    assert_eq!(
        core.limits,
        CoreLimits {
            upload_memory: 2048,
            source_memory: 1024,
            file_uploads: 3,
            variant_wait: Duration::from_secs(6),
            max_waiting_variants: 7,
            upload_idle_timeout: Duration::from_secs(3),
            image_upload_timeout: Duration::from_secs(4),
            image_storage_timeout: Duration::from_millis(500),
        }
    );

    let top = "server: { response_idle_timeout: 0s, shutdown_timeout: 0s }\n\
               limits: { upload_idle_timeout: 0s, image_upload_timeout: 0s, image_storage_timeout: 0ms, variant_wait: 0s, file_uploads: 0, max_waiting_variants: 0 }\n\
               image_processing: { queue_timeout: 0s }";
    assert_eq!(
        paths(&bucket_with("files: { enabled: true }", top)),
        [
            "server.response_idle_timeout",
            "server.shutdown_timeout",
            "limits.upload_idle_timeout",
            "limits.image_upload_timeout",
            "limits.image_storage_timeout",
            "limits.variant_wait",
            "image_processing.queue_timeout",
            "limits.file_uploads",
            "limits.max_waiting_variants",
        ]
    );
}

/// The default depends on `allow`.
#[test]
fn unknown_files() {
    for (settings, expected) in [
        ("", Unknown::Allow),
        (", unknown: deny", Unknown::Deny),
        (", allow: [pdf]", Unknown::Deny),
        (", allow: [pdf], unknown: allow", Unknown::Allow),
    ] {
        let files = format!("files: {{ enabled: true{settings} }}");
        let config = parse(&bucket_with(&files, "")).unwrap();
        let files = config.core.buckets["b"].files.as_ref().unwrap();
        assert_eq!(files.unknown, expected, "{settings}");
    }
}

#[test]
fn missing_public_urls() {
    let text = |server: &str| {
        format!(
            "storages: {{ s: {{ type: fs, path: /data }} }}\n{server}\nbuckets:\n  \
             a: {{ storage: s, files: {{ enabled: true }} }}\n  \
             b: {{ storage: s, public_url: {{ base: https://b.com }}, files: {{ enabled: true }} }}\n  \
             c: {{ storage: s, files: {{ enabled: true }} }}"
        )
    };
    let missing =
        |bucket: &str| format!("buckets.{bucket}.public_url: must be set here or in `server`");
    assert_eq!(problems(&text("")), [missing("a"), missing("c")]);
    let server = |base: &str| format!("server: {{ public_url: {{ base: '{base}' }} }}");
    assert_eq!(problems(&text(&server("https://a.com"))), [""; 0]);
    // Also of another bucket.
    assert_eq!(problems(&text(&server("https://b.com"))), [""; 0]);
    // Once, not for every bucket.
    assert_eq!(paths(&text(&server(""))), ["server.public_url"]);
}

/// `Urls::new` finds them, here only the path is added.
#[test]
fn overlapping_public_urls() {
    let text = |url: &str| {
        format!(
            "storages: {{ s: {{ type: fs, path: /data }} }}\n\
             server: {{ public_url: {{ base: https://x.com, with_moxyd: false }} }}\nbuckets:\n  \
             a: {{ storage: s, files: {{ enabled: true }} }}\n  \
             b: {{ storage: s, public_url: {{ {url} }}, files: {{ enabled: true }} }}\n  \
             moxyd: {{ storage: s, files: {{ enabled: true }} }}"
        )
    };
    let overlap = |bucket: &str, other: &str| {
        format!("buckets.{bucket}.public_url: its URLs overlap with those of bucket `{other}`")
    };
    assert_eq!(problems(&text("base: https://y.com")), [""; 0]);
    assert_eq!(
        problems(&text("base: https://x.com/a, with_moxyd: false")),
        [overlap("b", "a")]
    );
    assert_eq!(
        problems(&text("base: https://x.com")),
        [overlap("moxyd", "b")]
    );
}

#[test]
fn all_problems_at_once() {
    let config = bucket_with(
        "allow_plaintext: true\nttl: 0s\ntenants: { T: { ttl: 0s }, u: { images: { serve_orig: false } } }",
        "server: { public_url: { base: / }, cookie: '', cors: { origins: [a, '*'] } }",
    );
    assert_eq!(
        paths(&config),
        [
            "server.cookie",
            "server.cors.origins[0]",
            "server.cors.origins[1]",
            "buckets.b.allow_plaintext",
            "buckets.b.ttl",
            "buckets.b",
            "buckets.b.tenants.T",
            "buckets.b.tenants.T.ttl",
            "buckets.b.tenants.u.images.serve_orig",
            "server.public_url",
        ]
    );
}

#[test]
fn secrets_are_never_shown() {
    let config = parse(example(0)).unwrap();
    let text = format!("{config:?}");
    for secret in ["visible", KEY, SECRET, "66, 66"] {
        assert!(!text.contains(secret), "{secret}: {text}");
    }

    // Digits only, a boolean, a list, a map, not base64, YAML that is broken or
    // has a tag, and variables with a wrong name.
    let values = [
        "918273",
        "9182.73",
        "-918273",
        "'918273'",
        "[918273]",
        "{ a: 918273 }",
        "{ 918273: a }",
        "!918273",
        "!a 918273",
        "!!int a918273",
        "!!bool 918273",
        "*918273",
        "'${918273}'",
        "'${918273'",
        "'918273",
        "\"\\918273\"",
        "@918273",
        "'918273' 918273",
        "a: 918273: b",
        "[918273",
        "|918273",
        "{ 918273",
        "%918273",
        "`918273`",
    ];
    let places = [
        "storages: { s: { type: s3, bucket: b, secret_key: a, access_key: X } }\nbuckets: {}",
        "storages: { s: { access_key: a, secret_key: X, bucket: b, type: s3 } }\nbuckets: {}",
        "encryption: { active_key: 1, keys: [{ id: 1, key: X }] }\nstorages: {}\nbuckets: {}",
        "issuers: { a: { allow: [], keys: [{ id: a, secret: X }] } }\nstorages: {}\nbuckets: {}",
        // In the wrong place.
        "encryption: { active_key: 1, keys: [{ id: X, key: a }] }\nstorages: {}\nbuckets: {}",
        "encryption: { active_key: 1, keys: [X] }\nstorages: {}\nbuckets: {}",
        "encryption: { active_key: 1, keys: X }\nstorages: {}\nbuckets: {}",
        "issuers: { a: { allow: [], keys: X } }\nstorages: {}\nbuckets: {}",
        "issuers: { a: { allow: [], keys: [X] } }\nstorages: {}\nbuckets: {}",
    ];
    for place in places {
        for value in values {
            let text = place.replace('X', value);
            // Some are valid, except that there is no bucket.
            let err = parse(&text).unwrap_err();
            let shown = format!("{err} {err:?}");
            // An unknown field of a list of keys is not a secret.
            if value != "{ 918273: a }" && value != "{ a: 918273 }" {
                assert!(!shown.contains("918273"), "{text}\n{shown}");
            }
        }
    }

    let key = "issuers: { a: { allow: [], keys: [{ id: a, secret: 918273 }] } }\nstorages: {}\nbuckets: {}";
    assert_eq!(
        problems(key),
        ["issuers.a.keys[0].secret: invalid value, expected a string"]
    );
}

/// The variable of a secret in a setting that is not one.
#[test]
fn secrets_in_the_wrong_setting_are_never_shown() {
    let rest = "storages: {}\nbuckets: {}";
    let mut shown = vec![];
    for (path, text) in [
        (
            "encryption.active_key",
            format!("encryption: {{ active_key: '${{MOXYD_KEY_1}}', keys: [] }}\n{rest}"),
        ),
        (
            "encryption",
            format!("encryption: '${{MOXYD_KEY_1}}'\n{rest}"),
        ),
        (
            "issuers.a",
            format!("issuers: {{ a: '${{MOXYD_KEY_1}}' }}\n{rest}"),
        ),
        (
            "issuers.a.allow",
            format!("issuers: {{ a: {{ keys: [], allow: '${{MOXYD_KEY_1}}' }} }}\n{rest}"),
        ),
        (
            "storages.s.type",
            "storages: { s: { type: '${MOXYD_KEY_1}' } }\nbuckets: {}".into(),
        ),
    ] {
        let err = parse(&text).expect_err(path);
        // The path must stay, otherwise nobody finds the mistake.
        assert_eq!(err.problems[0].path, path);
        if format!("{err} {err:?}").contains(KEY) {
            shown.push(path);
        }
    }
    assert!(shown.is_empty(), "the secret is shown for {shown:?}");

    // Written directly.
    let text = format!("encryption: {{ active_key: '{KEY}', keys: [] }}\n{rest}");
    assert_eq!(
        problems(&text),
        ["encryption.active_key: invalid value, expected a whole number from 0 to 4294967295"]
    );
}

#[test]
fn unknown_storages() {
    let text = |storage: &str| {
        format!(
            "storages: {{ main: {{ type: fs, path: /data }} }}\nbuckets:\n  \
             a: {{ storage: main, public_url: {{ base: https://a.com }}, files: {{ enabled: true }} }}\n  \
             b: {{ storage: {storage}, public_url: {{ base: https://a.com }}, files: {{ enabled: true }} }}"
        )
    };

    assert_eq!(problems(&text("main")), [""; 0]);
    assert_eq!(
        problems(&text("mian")),
        ["buckets.b.storage: there is no storage `mian`"]
    );
    // `Storage::new` would show the secret.
    let found = problems(&text("'${MOXYD_KEY_1}'"));
    assert_eq!(
        found,
        ["buckets.b.storage: there is no storage with this name"]
    );
    // A variable is still allowed.
    let main = |_: &str| Some("main".to_owned());
    assert!(Config::parse(&text("'${STORAGE}'"), main).is_ok());
}

/// The type is right, so only a check finds the mistake.
#[test]
fn checks_do_not_quote_variables() {
    let key = "'${MOXYD_KEY_1}'";
    let issuer = |bucket: &str, tenant: &str| {
        format!(
            "issuers: {{ a: {{ keys: [], allow: [{{ bucket: {bucket}, tenants: [{tenant}], ops: [read] }}] }} }}"
        )
    };
    let files = "files: { enabled: true }";
    let with = |setting: &str| format!("{files}\n{setting}");
    for (path, settings, top) in [
        ("issuers.a.allow[0].bucket", files.into(), issuer(key, "t")),
        (
            "issuers.a.allow[0].tenants[0]",
            files.into(),
            issuer("b", key),
        ),
        (
            "server.cookie",
            files.into(),
            "server: { cookie: 'a ${MOXYD_KEY_1}' }".into(),
        ),
        (
            "server.public_url",
            files.into(),
            format!("server: {{ public_url: {{ base: {key} }} }}"),
        ),
        (
            "buckets.b.public_url",
            with(&format!("public_url: {{ base: {key} }}")),
            String::new(),
        ),
        (
            "buckets.b.cors.origins[0]",
            with(&format!("cors: {{ origins: [{key}] }}")),
            String::new(),
        ),
        (
            "buckets.b.tenants.t.parameter.pattern",
            with(&format!(
                "tenants: {{ t: {{ parameter: {{ name: id, pattern: '({}' }} }} }}",
                key.trim_matches('\'')
            )),
            String::new(),
        ),
    ] {
        let err = parse(&bucket_with(&settings, &top)).expect_err(path);
        assert_eq!(err.problems[0].path, path, "{err}");
        assert!(!format!("{err} {err:?}").contains(KEY), "{err}");
    }
}

#[test]
fn random_changes_never_panic() {
    // Every prefix of the example, and every line removed.
    let text = example(0);
    for (i, _) in text.char_indices() {
        let _ = parse(&text[..i]);
    }
    let lines: Vec<_> = text.lines().collect();
    for skipped in 0..lines.len() {
        let rest: Vec<_> = lines
            .iter()
            .enumerate()
            .filter(|(i, _)| *i != skipped)
            .map(|(_, line)| *line)
            .collect();
        let _ = parse(&rest.join("\n"));
    }
}

/// The value is hidden, but not what was expected.
#[test]
fn hidden_values_have_a_reason() {
    let rest = "storages: {}\nbuckets: {}";
    let issuer = |settings: &str| format!("issuers: {{ a: {{ {settings} }} }}\n{rest}");
    let rule = |ops: &str| {
        issuer(&format!(
            "keys: [], allow: [{{ bucket: b, tenants: [], ops: {ops} }}]"
        ))
    };
    let secret = |text: &str| issuer(&format!("allow: [], keys: [{{ id: a, secret: {text} }}]"));
    let encryption = |id: &str, key: &str| {
        format!("encryption: {{ active_key: {id}, keys: [{{ id: 1, key: {key} }}] }}\n{rest}")
    };
    let bucket = |setting: &str| bucket_with(&format!("files: {{ enabled: true }}\n{setting}"), "");

    for (text, problem) in [
        (
            rule("[raed]"),
            "issuers.a.allow[0].ops[0]: invalid value, expected one of `read`, `read_url`, `write`, `write_many`, `delete`",
        ),
        (
            rule("read"),
            "issuers.a.allow[0].ops: invalid value, expected a sequence",
        ),
        (
            issuer("keys: [], allow: [], max_lifetime: { read: 1y }"),
            "issuers.a.max_lifetime.read: invalid value, expected a duration such as `30s`",
        ),
        (
            encryption("one", KEY),
            "encryption.active_key: invalid value, expected a whole number from 0 to 4294967295",
        ),
        (
            encryption("1", "hello"),
            "encryption.keys[0].key: invalid value, the key is not valid base64",
        ),
        (
            secret("hello"),
            "issuers.a.keys[0].secret: invalid value, the key is not valid base64",
        ),
        (
            secret("aGVsbG8="),
            "issuers.a.keys[0].secret: invalid value, the key is not 32 bytes",
        ),
        (
            bucket("ttl: ${V}"),
            "buckets.b.ttl: invalid value, expected a duration such as `90d`, or `never`",
        ),
        (
            bucket("access: ${V}"),
            "buckets.b.access: invalid value, expected `private` or `public`",
        ),
        // Can never work, whatever the variable is.
        (
            bucket("encryption: ${V}"),
            "buckets.b.encryption: invalid value, expected a boolean, but a variable is always text",
        ),
        (
            bucket("images: { enabled: true, max_pixels: '${V}' }"),
            "buckets.b.images.max_pixels: invalid value, expected a non-negative whole number, \
             but a variable is always text",
        ),
    ] {
        let err = Config::parse(&text, |_| Some("30".into())).expect_err(problem);
        assert_eq!(err.to_string(), problem);
    }
}

/// Secrets that look like the messages from which a part is shown.
#[test]
fn secrets_that_look_like_messages_are_never_shown() {
    let tree = every_option();
    let mut errors = 0;
    for secret in [
        "visible",
        "invalid type: visible, expected visible",
        "invalid value: visible, expected visible",
        "unknown variant `visible`, expected `visible`",
        ", expected visible",
        "missing field visible",
        "unknown field visible",
        "\"visible\"\n, expected visible",
    ] {
        let value = |name: &str| match name {
            "SECRET" => Some(secret.to_owned()),
            name => var(name),
        };
        let mut check = |name: &str, tree: Value| {
            if let Err(err) = Config::parse(&yaml_serde::to_string(&tree).unwrap(), value) {
                errors += 1;
                let shown = format!("{err} {err:?}");
                assert!(!shown.contains("visible"), "{name}, {secret}: {shown}");
            }
        };

        for_each_value(&tree, &mut |name, change| {
            for text in ["${SECRET}", "a${SECRET}", "${SECRET}, expected a"] {
                check(name, change(&|value| *value = text.into()));
            }

            // Written directly. Names in rules are shown on purpose.
            let is_name = name.contains("\"tenants\"") || name.ends_with("String(\"bucket\")]");
            let is_hidden = ["encryption", "issuers"]
                .iter()
                .any(|section| name.starts_with(&format!("[String(\"{section}\")")));
            if (is_hidden && !is_name) || name.contains("access_key") || name.contains("secret_key")
            {
                check(name, change(&|value| *value = secret.into()));
            }
        });
    }
    assert!(errors > 1000, "{errors}");
}

#[test]
fn errors_do_not_name_rust_types() {
    let mut errors = 0;
    for new in [
        "[a]", "[[a]]", "[]", "a", "{ a: b }", "-5", "1.5", "300", "true",
    ] {
        let new: Value = yaml_serde::from_str(new).unwrap();
        for_each_value(&every_option(), &mut |name, change| {
            let tree = change(&|value| *value = new.clone());
            let Err(err) = parse(&yaml_serde::to_string(&tree).unwrap()) else {
                return;
            };
            errors += 1;
            let text = err.to_string();
            for word in ["struct ", "enum", "::", "u8", "u16", "u32", "u64", "usize"] {
                assert!(!text.contains(word), "{name}: {text}");
            }
        });
    }
    assert!(errors > 500, "{errors}");

    for (setting, problem) in [
        (
            "images: true",
            "buckets.b.images: invalid type: boolean `true`, expected settings of images",
        ),
        (
            "cors: [https://a.com]",
            "buckets.b.cors: invalid type: sequence, expected settings such as `origins`",
        ),
        (
            "images: { enabled: true, quality: 80 }",
            "buckets.b.images.quality: invalid type: integer `80`, expected settings such as `jpeg: 80`",
        ),
        (
            "images: { enabled: true, quality: { jpeg: 300 } }",
            "buckets.b.images.quality.jpeg: invalid value: integer `300`, expected a number from 1 to 100",
        ),
        (
            "images: { enabled: true, max_pixels: 50MP }",
            "buckets.b.images.max_pixels: invalid type: string \"50MP\", expected a non-negative whole number",
        ),
        (
            "access: [public]",
            "buckets.b.access: invalid type: sequence, expected a string",
        ),
    ] {
        assert_eq!(problems(&bucket_with(setting, "")), [problem]);
    }
}

#[test]
fn syntax_errors_have_their_place_once() {
    for (text, problem) in [
        (
            "a: b: c",
            "line 1, column 5: mapping values are not allowed in this context",
        ),
        // The second place is another one: where the list starts.
        (
            "a: 1\nb: [c",
            "line 3, column 1: did not find expected ',' or ']', \
             while parsing a flow sequence at line 2 column 4",
        ),
    ] {
        assert_eq!(problems(text), [problem], "{text}");
    }

    // The value could be a secret of digits only.
    let found = problems("a: 99999999999999999999");
    assert!(found[0].contains("a number is too large"), "{found:?}");
    assert!(!found[0].contains("999"), "{found:?}");
}

/// Without the name nobody finds the typo, but from a variable it can be a
/// secret.
#[test]
fn names_in_rules_are_shown_unless_they_are_variables() {
    let variable = "'${MOXYD_KEY_1}'";
    for (bucket, tenant, problem) in [
        ("famly", "t", "bucket: there is no bucket `famly`"),
        (variable, "t", "bucket: there is no bucket with this name"),
        (
            "b",
            "usres",
            "tenants[0]: there is no tenant `usres` in bucket `b`",
        ),
        // Has no special meaning, `no_tenant` is for that.
        (
            "b",
            "_default",
            "tenants[0]: there is no tenant `_default` in bucket `b`",
        ),
        (
            "b",
            variable,
            "tenants[0]: there is no tenant with this name in bucket `b`",
        ),
    ] {
        let rule = format!("bucket: {bucket}, tenants: [{tenant}], ops: [read]");
        let text = bucket_with(
            "files: { enabled: true }",
            &format!("issuers: {{ a: {{ keys: [], allow: [{{ {rule} }}] }} }}"),
        );
        assert_eq!(problems(&text), [format!("issuers.a.allow[0].{problem}")]);
    }
}

/// Above the limit of the type, so "a whole number" would not help.
#[test]
fn numbers_that_are_too_large_have_a_range() {
    let formats = "formats: { '*': [jpeg] }";
    for (text, problem) in [
        (
            variant_config("", &format!("width: 5000000000, {formats}")),
            "buckets.b.images.variants.v.width: invalid value: integer `5000000000`, \
             expected a whole number from 0 to 4294967295",
        ),
        (
            "encryption: { active_key: 4294967296, keys: [] }\nstorages: {}\nbuckets: {}".into(),
            "encryption.active_key: invalid value, expected a whole number from 0 to 4294967295",
        ),
    ] {
        assert_eq!(problems(&text), [problem]);
    }
}

/// Their own messages quote the value or do not help, so the text is fixed.
#[test]
fn hidden_text_settings_have_a_reason() {
    let listen = |value: &str| {
        bucket_with(
            "files: { enabled: true }",
            &format!("server: {{ listen: {value} }}"),
        )
    };
    let variant = |setting: &str| {
        variant_config(
            "",
            &format!("width: 80, {setting}, formats: {{ '*': [jpeg] }}"),
        )
    };
    let path = "buckets.b.images.variants.v";
    for (text, value, problem) in [
        (
            listen("'${V}'"),
            "8080",
            "server.listen: invalid value, expected an address such as `0.0.0.0:8080`".into(),
        ),
        (
            variant("background: '${V}'"),
            "white",
            format!("{path}.background: invalid value, expected `#rrggbb` or `transparent`"),
        ),
        (
            variant("aspect: '${V}'"),
            "16/9",
            format!("{path}.aspect: invalid value, expected proportions such as `16:9`"),
        ),
        (
            variant("aspect: '${V}'"),
            "0:9",
            format!("{path}.aspect: invalid value, a side of `aspect` must not be 0"),
        ),
    ] {
        let err = Config::parse(&text, |_| Some(value.into())).expect_err(&problem);
        assert_eq!(err.to_string(), problem);
    }

    // Without a variable, the value is shown.
    for (value, found) in [
        ("localhost:8080", "invalid value: string \"localhost:8080\""),
        ("8080", "invalid type: integer `8080`"),
    ] {
        assert_eq!(
            problems(&listen(value)),
            [format!(
                "server.listen: {found}, expected an address such as `0.0.0.0:8080`"
            )]
        );
    }
}
