//! `Config::changes`, section 10 of the spec, and what else is made of a whole
//! `Config`.

use moxyd_auth::Op;
use moxyd_config::Config;

const CONFIG: &str = r#"
server:
  listen: 0.0.0.0:8080
  public_url: { base: https://media.example.com }
  cors: { origins: ["https://a.com", "https://b.com"] }
storages:
  main: { type: fs, path: /data }
  s3: { type: s3, endpoint: "http://s3", bucket: b, access_key: visible, secret_key: visible, prefix: p }
encryption:
  active_key: 1
  keys:
    - { id: 1, key: "AQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQE=" }
    - { id: 2, key: "AgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgI=" }
issuers:
  app:
    keys:
      - { id: app-1, secret: "AwMDAwMDAwMDAwMDAwMDAwMDAwMDAwMDAwMDAwMDAwM=" }
      - { id: app-2, secret: "BAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQ=" }
    max_lifetime: { read: 24h }
    allow:
      - { bucket: one, no_tenant: true, tenants: [users], any_param: true, ops: [read, write] }
      - { bucket: two, no_tenant: true, ops: [write_many] }
  other:
    keys: [{ id: other-1, secret: "BQUFBQUFBQUFBQUFBQUFBQUFBQUFBQUFBQUFBQUFBQU=" }]
    allow: [{ bucket: two, no_tenant: true, ops: [read_url] }]
image_processing: { max_memory: 1GiB, max_job_memory: 512MiB }
buckets:
  one:
    storage: main
    encryption: true
    allow_plaintext: true
    ttl: 90d
    files: { enabled: true, max_size: 10MiB, allow: [pdf, zip], unknown: allow }
    images:
      enabled: true
      max_size: 5MiB
      max_pixels: 1000
      quality: { jpeg: 80 }
      variants:
        small: { width: 10, mode: sync, formats: { png: [png, webp], "*": [jpeg, webp] } }
        large: { width: 100, mode: sync, formats: { "*": [jpeg] } }
    tenants:
      users: { parameter: { name: id, pattern: "[0-9]+" } }
      public: { access: public }
  two:
    storage: s3
    files: { enabled: true }
"#;

fn parse(text: &str) -> Config {
    Config::parse(text, |_| None).unwrap_or_else(|err| panic!("{err}\n{text}"))
}

fn replace(from: &str, to: &str) -> String {
    assert_eq!(CONFIG.matches(from).count(), 1, "{from}");
    CONFIG.replace(from, to)
}

/// Without the messages.
fn changes(old: &str, new: &str) -> Vec<String> {
    let changes = parse(old).changes(&parse(new));
    let mut sorted = changes.clone();
    sorted.sort();
    assert_eq!(changes, sorted);
    changes
        .iter()
        .map(|change| {
            for secret in ["visible", "AQEB", "AgIC", "AwMD", "BAQE", "BQUF"] {
                assert!(!change.message.contains(secret), "{change:?}");
            }
            format!("{} {} {}", change.level, change.effect, change.path)
        })
        .collect()
}

const SDK: &str = "warn check issuers.app";
const SDK_OTHER: &str = "warn check issuers.other";

/// Every entry of the table in the spec, in both directions.
#[test]
fn every_change() {
    for (from, to, there, back) in [
        // Objects.
        (
            "  two:\n    storage: s3\n    files: { enabled: true }\n",
            "  two:\n    storage: s3\n    files: { enabled: true }\n  three:\n    storage: main\n    files: { enabled: true }\n",
            &[][..],
            &["error data buckets.three"][..],
        ),
        (
            "      public: { access: public }",
            "      renamed: { access: public }",
            &["error data buckets.one.tenants.public"],
            &["error data buckets.one.tenants.renamed"],
        ),
        (
            "users: { parameter: { name: id, pattern: \"[0-9]+\" } }",
            "users: {}",
            &["error data buckets.one.tenants.users.parameter", SDK],
            &["error data buckets.one.tenants.users.parameter", SDK],
        ),
        (
            "path: /data",
            "path: /other",
            &["error data buckets.one.storage"],
            &["error data buckets.one.storage"],
        ),
        (
            "path: /data",
            "path: /data, prefix: p",
            &["error data buckets.one.storage"],
            &["error data buckets.one.storage"],
        ),
        (
            "http://s3\"",
            "http://s4\"",
            &["error data buckets.two.storage"],
            &["error data buckets.two.storage"],
        ),
        (
            "bucket: b,",
            "bucket: c,",
            &["error data buckets.two.storage"],
            &["error data buckets.two.storage"],
        ),
        (
            "prefix: p }",
            "prefix: q }",
            &["error data buckets.two.storage"],
            &["error data buckets.two.storage"],
        ),
        (
            "files: { enabled: true, max_size",
            "files: { enabled: false, max_size",
            &["error data buckets.one.files", SDK],
            &[SDK],
        ),
        (
            "      enabled: true\n      max_size: 5MiB",
            "      enabled: false\n      max_size: 5MiB",
            &["error data buckets.one.images", SDK],
            &[SDK],
        ),
        (
            "    - { id: 2, key: \"AgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgI=\" }\n",
            "",
            &["error data encryption.keys.2"],
            &[],
        ),
        (
            "id: 2, key: \"AgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgI=\"",
            "id: 2, key: \"BgYGBgYGBgYGBgYGBgYGBgYGBgYGBgYGBgYGBgYGBgY=\"",
            &["error data encryption.keys.2"],
            &["error data encryption.keys.2"],
        ),
        (
            "    encryption: true\n    allow_plaintext: true\n",
            "",
            &["warn access buckets.one.encryption"],
            &[],
        ),
        (
            "    storage: s3\n",
            "    storage: s3\n    encryption: true\n",
            &["error data buckets.two.encryption"],
            &["warn access buckets.two.encryption"],
        ),
        (
            "    allow_plaintext: true\n",
            "",
            &["warn data buckets.one.allow_plaintext"],
            &[],
        ),
        (
            // Inherited by every tenant.
            "ttl: 90d",
            "ttl: 30d",
            &[
                "error data buckets.one.tenants.public.ttl",
                "error data buckets.one.tenants.users.ttl",
                "error data buckets.one.ttl",
            ],
            &[
                "warn access buckets.one.tenants.public.ttl",
                "warn access buckets.one.tenants.users.ttl",
                "warn access buckets.one.ttl",
            ],
        ),
        (
            "    storage: s3\n",
            "    storage: s3\n    ttl: 1d\n",
            &["error data buckets.two.ttl"],
            &["warn access buckets.two.ttl"],
        ),
        // URLs, tokens and uploads.
        (
            "public: { access: public }",
            "public: {}",
            &["error links buckets.one.tenants.public.access"],
            &["error access buckets.one.tenants.public.access"],
        ),
        (
            "      max_pixels: 1000\n",
            "      max_pixels: 1000\n      serve_orig: true\n",
            &[
                "error access buckets.one.tenants.public.images.serve_orig",
                "warn access buckets.one.images.serve_orig",
                "warn access buckets.one.tenants.users.images.serve_orig",
                SDK,
            ],
            &[
                "error links buckets.one.images.serve_orig",
                "error links buckets.one.tenants.public.images.serve_orig",
                "error links buckets.one.tenants.users.images.serve_orig",
                SDK,
            ],
        ),
        (
            "        large: { width: 100, mode: sync, formats: { \"*\": [jpeg] } }\n",
            "",
            &["error links buckets.one.images.variants.large", SDK],
            &[SDK],
        ),
        (
            // Still made of other images, so the SDK does not see it.
            "png: [png, webp]",
            "png: [png]",
            &["error links buckets.one.images.variants.small.formats"],
            &[],
        ),
        (
            "\"*\": [jpeg] }",
            "\"*\": [webp] }",
            &["error links buckets.one.images.variants.large.formats", SDK],
            &["error links buckets.one.images.variants.large.formats", SDK],
        ),
        (
            "https://media.example.com }",
            "https://media.example.com, with_moxyd: false }",
            &[
                "error links buckets.one.public_url",
                "error links buckets.two.public_url",
                SDK,
                SDK_OTHER,
            ],
            &[
                "error links buckets.one.public_url",
                "error links buckets.two.public_url",
                SDK,
                SDK_OTHER,
            ],
        ),
        (
            "server:\n",
            "server:\n  cookie: other\n",
            &["error links server.cookie", SDK, SDK_OTHER],
            &["error links server.cookie", SDK, SDK_OTHER],
        ),
        (
            "  other:\n    keys: [{ id: other-1, secret: \"BQUFBQUFBQUFBQUFBQUFBQUFBQUFBQUFBQUFBQUFBQU=\" }]\n    allow: [{ bucket: two, no_tenant: true, ops: [read_url] }]\n",
            "",
            &["error links issuers.other"],
            &["warn access issuers.other"],
        ),
        (
            "      - { id: app-2, secret: \"BAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQ=\" }\n",
            "",
            &["error links issuers.app.keys.app-2"],
            &["warn access issuers.app.keys.app-2"],
        ),
        (
            "BAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQ=",
            "BgYGBgYGBgYGBgYGBgYGBgYGBgYGBgYGBgYGBgYGBgY=",
            &["error links issuers.app.keys.app-2"],
            &["error links issuers.app.keys.app-2"],
        ),
        (
            "      - { bucket: two, no_tenant: true, ops: [write_many] }\n",
            "",
            &["error links issuers.app.allow", SDK],
            &["warn access issuers.app.allow", SDK],
        ),
        (
            "ops: [read, write] }",
            "ops: [read] }",
            &[
                "error links issuers.app.allow",
                "error links issuers.app.allow",
                SDK,
            ],
            &[
                "warn access issuers.app.allow",
                "warn access issuers.app.allow",
                SDK,
            ],
        ),
        (
            "any_param: true, ",
            "",
            &[
                "error links issuers.app.allow",
                "error links issuers.app.allow",
                SDK,
            ],
            &[
                "warn access issuers.app.allow",
                "warn access issuers.app.allow",
                SDK,
            ],
        ),
        (
            "    allow_plaintext: true\n",
            "    allow_plaintext: true\n    require_tenant: true\n",
            &["error links buckets.one.require_tenant", SDK],
            &[SDK],
        ),
        (
            "\"https://a.com\", ",
            "",
            &[
                "error links buckets.one.cors",
                "error links buckets.two.cors",
            ],
            &[
                "warn access buckets.one.cors",
                "warn access buckets.two.cors",
            ],
        ),
        (
            "    storage: s3\n",
            "    storage: s3\n    cors: { origins: [\"*\"] }\n",
            &[
                "warn links buckets.two.cors",
                "warn access buckets.two.cors",
            ],
            &["error links buckets.two.cors"],
        ),
        // Only for some uploads.
        (
            "max_size: 10MiB",
            "max_size: 9MiB",
            &["warn links buckets.one.files.max_size"],
            &[],
        ),
        (
            "max_size: 5MiB",
            "max_size: 4MiB",
            &["warn links buckets.one.images.max_size"],
            &[],
        ),
        (
            "max_pixels: 1000",
            "max_pixels: 999",
            &["warn links buckets.one.images.max_pixels"],
            &[],
        ),
        (
            "max_pixels: 1000",
            "max_pixels: { png: 900, webp: 2000, '*': 1000 }",
            &["warn links buckets.one.images.max_pixels.png"],
            &["warn links buckets.one.images.max_pixels.webp"],
        ),
        (
            "max_size: 5MiB",
            "max_size: { png: 5MiB, '*': 5MiB }",
            &[],
            &[],
        ),
        (
            "width: 100,",
            "width: 100, tiles: 512,",
            &[
                "error links buckets.one.images.variants.large.tiles",
                "warn cost buckets.one.images.variants.large",
            ],
            &[
                "error links buckets.one.images.variants.large.tiles",
                "warn cost buckets.one.images.variants.large",
            ],
        ),
        (
            "[pdf, zip]",
            "[pdf]",
            &["warn links buckets.one.files.allow"],
            &[],
        ),
        (
            "allow: [pdf, zip], ",
            "",
            &[],
            &["warn links buckets.one.files.allow"],
        ),
        (
            "unknown: allow",
            "unknown: deny",
            &["warn links buckets.one.files.unknown"],
            &[],
        ),
        (
            "read: 24h",
            "read: 12h",
            &["warn links issuers.app.max_lifetime.read", SDK],
            &["warn access issuers.app.max_lifetime.read", SDK],
        ),
        (
            "read: 24h",
            "read: 24h, read_url: 1d, write: 1m",
            &[
                "warn links issuers.app.max_lifetime.read_url",
                "warn links issuers.app.max_lifetime.write",
                SDK,
            ],
            &[
                "warn access issuers.app.max_lifetime.read_url",
                "warn access issuers.app.max_lifetime.write",
                SDK,
            ],
        ),
        (
            "public: { access: public }",
            "public: { access: public, cdn: revalidate }",
            &["warn access buckets.one.tenants.public.cdn"],
            &[],
        ),
        // Work, and what somebody has to look at.
        (
            "quality: { jpeg: 80 }",
            "quality: { jpeg: 81 }",
            &[
                "warn cost buckets.one.images.variants.large",
                "warn cost buckets.one.images.variants.small",
            ],
            &[
                "warn cost buckets.one.images.variants.large",
                "warn cost buckets.one.images.variants.small",
            ],
        ),
        (
            "width: 100,",
            "width: 101,",
            &["warn cost buckets.one.images.variants.large"],
            &["warn cost buckets.one.images.variants.large"],
        ),
        (
            "[0-9]+",
            "[0-9]{1,5}",
            &[
                "warn check buckets.one.tenants.users.parameter.pattern",
                SDK,
            ],
            &[
                "warn check buckets.one.tenants.users.parameter.pattern",
                SDK,
            ],
        ),
        (
            ":8080",
            ":8081",
            &["warn check server.listen"],
            &["warn check server.listen"],
        ),
        (
            "max_job_memory: 512MiB",
            "max_job_memory: 511MiB",
            &["warn check image_processing.max_job_memory"],
            &[],
        ),
    ] {
        let new = replace(from, to);
        assert_eq!(changes(CONFIG, &new), there, "{from:?} -> {to:?}");
        assert_eq!(changes(&new, CONFIG), back, "{to:?} -> {from:?}");
    }
}

#[test]
fn no_change() {
    assert_eq!(changes(CONFIG, CONFIG), [""; 0]);
    for (from, to) in [
        // Another way to write the same.
        ("[pdf, zip]", "[zip, pdf]"),
        ("10MiB", "10240KiB"),
        ("ttl: 90d", "ttl: 2160h"),
        ("read: 24h", "read: 24h, write: 1h"),
        ("path: /data", "path: /data/, prefix: /"),
        ("http://s3\"", "http://s3/\""),
        ("prefix: p }", "prefix: /p/ }"),
        ("max_job_memory: 512MiB", "max_queue: 16"),
        (
            "\"https://a.com\", \"https://b.com\"",
            "\"https://b.com\", \"https://a.com\"",
        ),
        (
            "tenants: [users], any_param: true, ops: [read, write] }",
            "any_param: true, ops: [write, read] }\n      - { bucket: one, tenants: [users], any_param: true, ops: [read, write] }",
        ),
        // Nothing for users.
        ("access_key: visible", "access_key: visible2, region: r"),
        ("active_key: 1", "active_key: 2"),
        ("width: 100, mode: sync", "width: 100, mode: lazy"),
        ("[jpeg, webp]", "[webp, jpeg]"),
        ("server:\n", "server:\n  shutdown_timeout: 1s\n"),
        ("server:\n", "limits: { file_uploads: 1 }\nserver:\n"),
        ("    storage: s3\n", "    storage: s3\n    max_age: 1h\n"),
    ] {
        let new = replace(from, to);
        assert_eq!(changes(CONFIG, &new), [""; 0], "{from:?} -> {to:?}");
        assert_eq!(changes(&new, CONFIG), [""; 0], "{to:?} -> {from:?}");
    }

    // Only the name of a storage.
    let new = CONFIG.replace("  main:", "  renamed:");
    let new = new.replace("storage: main", "storage: renamed");
    assert_eq!(changes(CONFIG, &new), [""; 0]);
}

#[test]
fn messages() {
    for (from, to, message) in [
        (
            "ttl: 90d",
            "ttl: 30d",
            "90d -> 30d, older objects expire at once",
        ),
        (
            "    ttl: 90d\n",
            "",
            "90d -> never, expired objects can be read again",
        ),
        (
            "10MiB",
            "9MiB",
            "10MiB -> 9MiB, some uploads may be refused",
        ),
        (
            "png: [png, webp]",
            "png: [png]",
            "no longer `webp` of png images, URLs with this format are 404",
        ),
        (
            "read: 24h",
            "read: 12h",
            "1d -> 12h, longer ones are 401, also those that are already out",
        ),
        (
            "[pdf, zip]",
            "[pdf]",
            "no longer `zip`, some uploads may be refused",
        ),
        (
            "ops: [write_many]",
            "ops: [write]",
            "no longer `write_many` for `two`",
        ),
    ] {
        let changes = parse(CONFIG).changes(&parse(&replace(from, to)));
        assert_eq!(changes[0].message, message);
    }
}

#[test]
fn config_of_the_sdk() {
    let config = parse(CONFIG);
    let sdk = config.for_sdk("app", "app-2").unwrap();
    let json = r#"{
  "version": 1,
  "key_id": "app-2",
  "cookie": "moxyd_token",
  "max_lifetime": {
    "read": 86400,
    "read_url": 604800,
    "write": 3600
  },
  "buckets": {
    "one": {
      "public_url": {
        "base": "https://media.example.com",
        "with_moxyd": true
      },
      "files": {},
      "images": {
        "variants": {
          "large": [
            "jpeg"
          ],
          "small": [
            "jpeg",
            "png",
            "webp"
          ]
        }
      },
      "no_tenant": {
        "public": false,
        "serve_orig": false,
        "ops": [
          "read",
          "write"
        ],
        "read_any": true
      },
      "tenants": {
        "users": {
          "parameter": {
            "name": "id",
            "pattern": "[0-9]+"
          },
          "public": false,
          "serve_orig": false,
          "ops": [
            "read",
            "write"
          ],
          "read_any": true
        }
      }
    },
    "two": {
      "public_url": {
        "base": "https://media.example.com",
        "with_moxyd": true
      },
      "files": {},
      "no_tenant": {
        "public": false,
        "serve_orig": false,
        "ops": [
          "write_many"
        ]
      }
    }
  }
}
"#;
    assert_eq!(sdk.to_json(), json);
    let other = config.for_sdk("other", "other-1").unwrap();
    assert_eq!(other.buckets.keys().collect::<Vec<_>>(), ["two"]);

    assert!(config.for_sdk("app", "other-1").is_none());
    assert!(config.for_sdk("nobody", "app-1").is_none());
}

/// The SDK must not make upload URLs that are always refused.
#[test]
fn uploads_that_need_a_tenant() {
    let require = |text: &str, bucket: &str| {
        let storage = format!("  {bucket}\n");
        assert_eq!(text.matches(&storage).count(), 1);
        text.replace(&storage, &format!("{storage}    require_tenant: true\n"))
    };
    let config = parse(&require(CONFIG, "one:"));
    let sdk = config.for_sdk("app", "app-1").unwrap();
    let one = &sdk.buckets["one"];
    // Older objects can still be read.
    assert_eq!(one.no_tenant.as_ref().unwrap().ops, [Op::Read]);
    assert_eq!(one.tenants["users"].place.ops, [Op::Read, Op::Write]);

    // Nothing is left.
    let text = replace(
        "    files: { enabled: true }\n",
        "    files: { enabled: true }\n    tenants: { t: {} }\n",
    );
    let config = parse(&require(&text, "two:"));
    let sdk = config.for_sdk("app", "app-1").unwrap();
    assert!(!sdk.buckets.contains_key("two"));
}

#[test]
fn placeholders() {
    let secret = "AwMDAwMDAwMDAwMDAwMDAwMDAwMDAwMDAwMDAwMDAwM=";
    let text = replace(secret, "${SECRET}")
        .replace("AQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQE=", "${KEY}")
        .replace(
            "https://media.example.com",
            "\"https://${HOST}.example.com\"",
        );
    assert!(Config::parse(&text, |_| None).is_err());

    let var = |name: &str| (name == "HOST").then(|| "media".into());
    let (config, placeholders) = Config::parse_with_placeholders(&text, var).unwrap();
    let (again, _) = Config::parse_with_placeholders(&text, var).unwrap();
    assert_eq!(config.changes(&again), []);
    let json = config.for_sdk("app", "app-1").unwrap().to_json();
    assert_eq!(
        json,
        parse(CONFIG).for_sdk("app", "app-1").unwrap().to_json()
    );
    assert_eq!(placeholders.find_in(&json), [""; 0]);

    // Two variables count as two values. Empty is not set.
    let renamed = text.replace("${SECRET}", "${OTHER}");
    let (renamed, _) = Config::parse_with_placeholders(&renamed, var).unwrap();
    assert_eq!(config.changes(&renamed).len(), 1);
    let pattern = text.replace("[0-9]+", "${PATTERN}");
    let empty = |name: &str| var(name).or_else(|| Some(String::new()));
    let (config, placeholders) = Config::parse_with_placeholders(&pattern, empty).unwrap();
    let json = config.for_sdk("app", "app-1").unwrap().to_json();
    assert_eq!(placeholders.find_in(&json), ["PATTERN"]);

    let text = text.replace("ttl: 90d", "ttl: \"${TTL}\"");
    let err = Config::parse_with_placeholders(&text, var).unwrap_err();
    let err = err.to_string();
    assert!(err.starts_with("buckets.one.ttl: "), "{err}");
    assert!(err.contains("`TTL`") && !err.contains("KEY"), "{err}");
}

/// The URLs of tiles stay the same when their grid changes.
#[test]
fn changes_of_tiles() {
    const LARGE: &str = "buckets.one.images.variants.large";
    let with = |settings: &str| replace("width: 100,", settings);
    let old = with("width: 1000, tiles: 512,");
    for (settings, expected) in [
        ("width: 1000, tiles: 256,", &["error links .tiles"][..]),
        ("width: 900, tiles: 256,", &["error links .tiles"]),
        ("width: 900, tiles: 512,", &["warn links .width"]),
        ("tiles: 512,", &["warn links .width"]),
        (
            "height: 900, tiles: 512,",
            &["warn links .height", "warn links .width"],
        ),
        ("width: 1000, tiles: 512, background: '#000000',", &[]),
        ("width: 1000, tiles: 512, quality: { jpeg: 50 },", &[]),
    ] {
        let mut expected: Vec<_> = expected
            .iter()
            .map(|change| change.replace(" .", &format!(" {LARGE}.")))
            .collect();
        expected.push(format!("warn cost {LARGE}"));
        let new = with(settings);
        assert_eq!(changes(&old, &new), expected, "{settings}");
    }
    // Without tiles, a name stays the whole picture.
    let changes = changes(&with("width: 1000,"), &with("width: 900,"));
    assert_eq!(changes, [format!("warn cost {LARGE}")]);
}
