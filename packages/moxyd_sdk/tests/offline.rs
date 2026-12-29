//! Everything that needs no moxyd.

mod support;

use std::time::Duration;

use cookie_store::CookieStore;
use moxyd_sdk::{
    Config, Error, MediaType, Moxyd, Op, PublicUrl, ReadArea, Settings, Uuid,
    config::{Bucket, Files, Place},
};
use support::{SECRET, config, moxyd, settings};
use url::Url;

const HOUR: Duration = Duration::from_secs(3600);
const ID: &str = "01a2a995-da60-7000-8000-000000000001";

fn id() -> Uuid {
    ID.parse().unwrap()
}

#[test]
fn urls() {
    let moxyd = moxyd(|_| {});
    let bucket = moxyd.bucket("my-bucket").unwrap();
    let area = bucket.tenant_value("users", "123").unwrap();
    assert_eq!(area.to_string(), "my-bucket/users/123");

    let base = "https://media.example.com/moxyd/my-bucket/users/123";
    let url = area.upload_url(MediaType::Images, Some(10), HOUR).unwrap();
    assert!(url.starts_with(&format!("{base}/images?token=v1.backend-1.")));

    let image = area.object(MediaType::Images, id()).unwrap();
    assert_eq!((image.id(), image.media()), (id(), MediaType::Images));
    for (url, name) in [
        (image.template(), "{variant}"),
        (image.variant("small"), "small"),
        (image.variant("small.webp"), "small.webp"),
        (image.variant("small@2_1_0"), "small@2_1_0"),
        (image.variant("small@0_0_0.webp"), "small@0_0_0.webp"),
        (image.tiles_info("small"), "small.json"),
        (image.orig(), "_orig"),
    ] {
        let url = url.unwrap();
        let expected = format!("{base}/images/{ID}/{name}");
        assert_eq!(
            (url.as_str(), url.to_string()),
            (&*expected, expected.clone())
        );
        assert_eq!(
            area.object_from_url(&expected, MediaType::Images).unwrap(),
            image
        );

        let signed = url.signed(HOUR).unwrap();
        assert!(signed.starts_with(&format!("{expected}?")), "{signed}");
        let result = area.object_from_url(&signed, MediaType::Images);
        assert!(matches!(result, Err(Error::NotMoxyd)));
    }

    // From another place, or not from moxyd at all.
    for (url, is_other) in [
        (format!("{base}/files/{ID}/_orig"), true),
        (format!("{base}4/images/{ID}/_orig"), true),
        (
            format!("https://media.example.com/moxyd/my-bucket/images/{ID}/_orig"),
            true,
        ),
        (
            format!("https://evil.com/moxyd/my-bucket/images/{ID}/_orig"),
            false,
        ),
        (format!("{base}/images/{ID}"), false),
        ("javascript:alert(1)".into(), false),
    ] {
        let err = area.object_from_url(&url, MediaType::Images).unwrap_err();
        assert_eq!(matches!(err, Error::OtherPlace), is_other, "{url}: {err}");
        assert!(err.is_bad_input());
    }
    let random = Uuid::from_u128(1);
    let err = area.object(MediaType::Images, random).unwrap_err();
    assert!(matches!(err, Error::NotMoxyd));
}

/// The table of the spec, section 3.
#[test]
fn checks() {
    let mut config = config();
    let bucket = config.buckets.get_mut("my-bucket").unwrap();
    let place = |public, ops: &[Op]| Place {
        public,
        ops: ops.to_vec(),
        ..Place::default()
    };
    for (name, place) in [
        ("public", place(true, &[Op::Read, Op::Write])),
        ("urls", place(false, &[Op::ReadUrl])),
        ("import", place(false, &[Op::WriteMany])),
    ] {
        let tenant = moxyd_sdk::config::Tenant {
            parameter: None,
            place,
        };
        bucket.tenants.insert(name.into(), tenant);
    }
    let files_only = Bucket {
        images: None,
        no_tenant: None,
        ..bucket.clone()
    };
    config.buckets.insert("files".into(), files_only);
    let moxyd = Moxyd::new(settings(config)).unwrap();
    let bucket = moxyd.bucket("my-bucket").unwrap();
    let user = bucket.tenant_value("users", "1").unwrap();
    let (files, images) = (MediaType::Files, MediaType::Images);

    let unknown = |err: Error| assert!(matches!(err, Error::UnknownPlace(_)), "{err}");
    unknown(moxyd.bucket("other").unwrap_err());
    unknown(bucket.tenant("other").unwrap_err());
    unknown(bucket.tenant("users").unwrap_err());
    unknown(bucket.tenant_value("public", "1").unwrap_err());
    let files_only = moxyd.bucket("files").unwrap();
    unknown(files_only.no_tenant().unwrap_err());
    let file_user = files_only.tenant_value("users", "1").unwrap();
    unknown(file_user.upload_url(images, None, HOUR).unwrap_err());
    unknown(file_user.object(images, id()).unwrap_err());
    let image = user.object(images, id()).unwrap();
    for name in ["large", "small.gif", "small.", "", "_orig", "small/x"] {
        unknown(image.variant(name).unwrap_err());
        unknown(image.tiles_info(name).unwrap_err());
    }
    for name in ["small.webp", "small.json", "small@0_0_0"] {
        unknown(image.tiles_info(name).unwrap_err());
    }
    let file = user.object(files, id()).unwrap();
    unknown(file.variant("small").unwrap_err());
    unknown(file.tiles_info("small").unwrap_err());
    unknown(file.template().unwrap_err());
    file.orig().unwrap();
    let no_tenant = bucket.no_tenant().unwrap();
    unknown(no_tenant.object(images, id()).unwrap().orig().unwrap_err());

    for value in ["", "a", "1/2", "..", &"1".repeat(21), "1\n"] {
        let err = bucket.tenant_value("users", value).unwrap_err();
        assert!(matches!(&err, Error::InvalidValue { parameter } if parameter == "user_id"));
        assert!(!err.is_bad_input());
    }

    let not_allowed = |err: Error, expected: Op, text: &str| {
        assert!(
            matches!(&err, Error::NotAllowed { op, .. } if *op == expected),
            "{err}"
        );
        assert!(err.to_string().ends_with(text), "{err}");
    };
    let urls = bucket.tenant("urls").unwrap();
    let import = bucket.tenant("import").unwrap();
    let text = "`write` for `my-bucket/urls`";
    not_allowed(
        urls.upload_url(files, None, HOUR).unwrap_err(),
        Op::Write,
        text,
    );
    let err = import.upload_url(files, None, HOUR).unwrap_err();
    not_allowed(err, Op::Write, "`write` for `my-bucket/import`");
    import.reusable_upload_url(files, None, HOUR).unwrap();
    let err = user.reusable_upload_url(files, None, HOUR).unwrap_err();
    not_allowed(err, Op::WriteMany, "`write_many` for `my-bucket/users/1`");
    let err = moxyd.cookie([&user, &urls], HOUR).unwrap_err();
    not_allowed(err, Op::Read, "`read` for `my-bucket/urls`");
    let url = no_tenant.object(files, id()).unwrap().orig().unwrap();
    not_allowed(
        url.signed(HOUR).unwrap_err(),
        Op::ReadUrl,
        "for `my-bucket`",
    );
    let err = bucket.whole().unwrap_err();
    not_allowed(err, Op::Read, "`read` for `my-bucket/*`");
    let err = bucket.whole_tenant("users").unwrap_err();
    not_allowed(err, Op::Read, "`read` for `my-bucket/users/*`");

    // A public place needs no signature, and no right to make one.
    let public = bucket.tenant("public").unwrap();
    let url = public.object(files, id()).unwrap().orig().unwrap();
    assert_eq!(url.signed(HOUR).unwrap(), url.as_str());

    // The limits are 1 hour, 1 day and 7 days. A signed URL has 1 hour more.
    let second = Duration::from_secs(1);
    let too_long = |result: Result<String, Error>| {
        assert!(
            matches!(result, Err(Error::LifetimeTooLong { .. })),
            "{result:?}"
        );
    };
    user.upload_url(files, None, HOUR).unwrap();
    too_long(user.upload_url(files, None, HOUR + second));
    moxyd.cookie([&user], 24 * HOUR).unwrap();
    too_long(moxyd.cookie([&user], 24 * HOUR + second));
    let url = file.orig().unwrap();
    url.signed(167 * HOUR).unwrap();
    too_long(url.signed(167 * HOUR + second));
    for result in [
        user.upload_url(files, None, Duration::ZERO),
        user.upload_url(files, Some(0), HOUR),
        moxyd.cookie([&user], Duration::ZERO),
        url.signed(Duration::ZERO),
        moxyd.cookie([] as [ReadArea; 0], HOUR),
    ] {
        assert!(
            matches!(result, Err(Error::InvalidArgument(_))),
            "{result:?}"
        );
    }
}

#[test]
fn whole_places() {
    let mut config = config();
    let bucket = config.buckets.get_mut("my-bucket").unwrap();
    bucket.tenants.get_mut("users").unwrap().place.read_any = true;
    let moxyd = Moxyd::new(settings(config)).unwrap();
    let bucket = moxyd.bucket("my-bucket").unwrap();
    let whole = [
        bucket.whole().unwrap(),
        bucket.whole_tenant("users").unwrap(),
    ];
    let cookie = moxyd.cookie(&whole, HOUR).unwrap();
    assert!(cookie.contains("; Path=/moxyd/my-bucket;"), "{cookie}");
}

/// With what a browser does, not with the text.
#[test]
fn cookies() {
    let public_url = |base: &str, with_moxyd| PublicUrl {
        base: base.into(),
        with_moxyd,
    };
    // Where they are, which domain, and which paths get the cookie or not.
    for (one, two, domain, with, without) in [
        (
            public_url("https://media.example.com", true),
            public_url("https://media.example.com", true),
            Some("Example.com"),
            &[
                "https://media.example.com/moxyd/one/users/1/files/x",
                "https://media.example.com/moxyd/two/files/x",
            ][..],
            &[
                "https://media.example.com/",
                "https://media.example.com/moxydx",
            ][..],
        ),
        (
            public_url("https://a.example.com/x", false),
            public_url("https://b.example.com/x", false),
            Some("example.com"),
            &[
                "https://a.example.com/x/one/users/1/files/x",
                "https://b.example.com/x/two/files/x",
            ],
            &[
                "https://a.example.com/y",
                "http://a.example.com/x/one/users/1",
            ],
        ),
        (
            public_url("http://localhost:8080", true),
            public_url("http://localhost:8081", false),
            None,
            &[
                "http://localhost:8080/moxyd/one/users/1/files/x",
                "http://localhost:8081/two/files/x",
            ],
            &["http://other/two"],
        ),
    ] {
        let mut config = config();
        let mut bucket = config.buckets.remove("my-bucket").unwrap();
        for (name, url) in [("one", &one), ("two", &two)] {
            bucket.public_url = url.clone();
            config.buckets.insert(name.into(), bucket.clone());
        }
        let mut settings = settings(config);
        settings.cookie_domain = domain.map(Into::into);
        let moxyd = Moxyd::new(settings).unwrap();
        let user = moxyd.bucket("one").unwrap();
        let user = user.tenant_value("users", "1").unwrap();
        let other = moxyd.bucket("two").unwrap().no_tenant().unwrap();

        // The site is on the domain itself. Moxyd never sets the cookie.
        let site = with[0].parse::<Url>().unwrap();
        let mut jar = CookieStore::default();
        let has = |jar: &CookieStore, url: &str| {
            let url = url.parse().unwrap();
            jar.get_request_values(&url).count()
        };
        let cookie = moxyd.cookie([&user, &other], HOUR).unwrap();
        assert!(cookie.contains("; HttpOnly"), "{cookie}");
        assert_eq!(cookie.contains("; Secure"), with[0].starts_with("https"));
        jar.parse(&cookie, &site).unwrap();
        for url in with {
            assert_eq!(has(&jar, url), 1, "{url} {cookie}");
        }
        for url in without {
            assert_eq!(has(&jar, url), 0, "{url} {cookie}");
        }

        // Replaced, not added.
        jar.parse(&moxyd.cookie([&user, &other], HOUR).unwrap(), &site)
            .unwrap();
        assert_eq!(has(&jar, with[1]), 1);
        let removed = moxyd.remove_cookie([&user, &other]).unwrap();
        jar.parse(&removed, &site).unwrap();
        for url in with {
            assert_eq!(has(&jar, url), 0, "{url} {removed}");
        }

        // One place alone: nothing else gets it.
        let cookie = moxyd.cookie([&user], HOUR).unwrap();
        jar.parse(&cookie, &site).unwrap();
        assert_eq!(has(&jar, with[0]), 1);
        assert_eq!(has(&jar, &with[0].replace("/users/1/", "/users/2/")), 0);
        assert_eq!(has(&jar, with[1]), 0);
    }
}

#[test]
fn cookies_that_a_browser_would_drop() {
    let area = |domain: Option<&str>| {
        let moxyd = moxyd(|settings| {
            settings.cookie_domain = domain.map(Into::into);
            let bucket = settings.config.buckets["my-bucket"].clone();
            let other = Bucket {
                public_url: PublicUrl {
                    base: "https://media.other.com".into(),
                    with_moxyd: true,
                },
                ..bucket
            };
            settings.config.buckets.insert("other".into(), other);
        });
        let place = |name| moxyd.bucket(name).unwrap().no_tenant().unwrap();
        let areas = [place("my-bucket"), place("other")];
        (moxyd.clone(), areas)
    };
    for (domain, one, both) in [
        (None, true, false),
        (Some("example.com"), true, false),
        (Some("a.example.com"), false, false),
        (Some("dia.example.com"), false, false),
    ] {
        let (moxyd, areas) = area(domain);
        let is_ok = |result: Result<String, Error>| match result {
            Ok(_) => true,
            Err(Error::CookieDomain(_)) => false,
            Err(err) => panic!("{err}"),
        };
        assert_eq!(is_ok(moxyd.cookie(&areas[..1], HOUR)), one, "{domain:?}");
        assert_eq!(is_ok(moxyd.cookie(&areas, HOUR)), both, "{domain:?}");
        assert_eq!(is_ok(moxyd.remove_cookie(&areas)), both, "{domain:?}");
    }

    let moxyd = moxyd(|_| {});
    let bucket = moxyd.bucket("my-bucket").unwrap();
    let users = (10_000..10_200).map(|id| bucket.tenant_value("users", &id.to_string()).unwrap());
    let result = moxyd.cookie(users, HOUR);
    assert!(matches!(result, Err(Error::CookieTooLarge)));
}

#[test]
fn configs() {
    let config = config();
    assert_eq!(Config::from_json(&config.to_json()).unwrap(), config);

    // By hand, with only what is needed.
    let minimal = r#"{
        "version": 1, "key_id": "a", "cookie": "c",
        "buckets": { "b": {
            "public_url": { "base": "http://localhost" },
            "files": {},
            "no_tenant": { "ops": ["read_url", "write"] }
        } }
    }"#;
    let config = Config::from_json(minimal).unwrap();
    let bucket = &config.buckets["b"];
    assert_eq!(bucket.files, Some(Files {}));
    assert!(bucket.public_url.with_moxyd);
    let moxyd = Moxyd::new(settings(config)).unwrap();
    let area = moxyd.bucket("b").unwrap().no_tenant().unwrap();
    // Limits that are not known are left to moxyd.
    area.upload_url(MediaType::Files, None, 1000 * HOUR)
        .unwrap();

    // From a newer moxyd.
    let newer = minimal
        .replace("\"files\": {}", "\"files\": { \"new\": 1 }, \"videos\": {}")
        .replace("\"write\"]", "\"write\", \"fly\"], \"new\": [1]")
        .replace("\"version\": 1", "\"version\": 1, \"new\": null");
    let newer = Config::from_json(&newer).unwrap();
    assert_eq!(newer, Config::from_json(minimal).unwrap());

    for (from, to, reason) in [
        (
            "\"version\": 1",
            "\"version\": 2, \"key_id\": 5",
            "version 2",
        ),
        ("\"version\": 1,", "", "`version`"),
        ("\"key_id\": \"a\"", "\"key\": \"a\"", "`key_id`"),
    ] {
        let text = minimal.replace(from, to);
        let err = Config::from_json(&text).unwrap_err().to_string();
        assert!(err.contains(reason), "{err}");
    }
}

#[test]
fn invalid_settings() {
    for (name, change) in [
        (
            "cookie",
            &(|settings: &mut Settings| settings.config.cookie = "a;b".into()) as &dyn Fn(&mut _),
        ),
        ("cookie_domain", &|settings: &mut Settings| {
            settings.cookie_domain = Some("https://a".into())
        }),
        ("endpoint", &|settings: &mut Settings| {
            settings.endpoint = Some("moxyd:8080".into())
        }),
        ("endpoint", &|settings: &mut Settings| {
            settings.endpoint = Some("http://moxyd/a?b".into())
        }),
        ("key", &|settings: &mut Settings| {
            settings.config.key_id = "a.b".into()
        }),
        ("version", &|settings: &mut Settings| {
            settings.config.version = 2
        }),
        ("regular expression", &|settings: &mut Settings| {
            let bucket = settings.config.buckets.get_mut("my-bucket").unwrap();
            let users = bucket.tenants.get_mut("users").unwrap();
            users.parameter.as_mut().unwrap().pattern = "(".into();
        }),
    ] {
        let mut settings = settings(config());
        change(&mut settings);
        let err = Moxyd::new(settings).unwrap_err();
        assert!(matches!(err, Error::InvalidConfig(_)), "{name}: {err}");
        assert!(err.to_string().contains(name), "{name}: {err}");
    }
    let mut settings = settings(config());
    settings.endpoint = Some("https://moxyd".into());
    assert_eq!(Moxyd::new(settings).is_ok(), cfg!(feature = "tls"));
}

#[test]
fn secrets_are_hidden() {
    let settings = settings(config());
    let text = format!("{settings:?}");
    let moxyd = Moxyd::new(settings).unwrap();
    let area = moxyd.bucket("my-bucket").unwrap().no_tenant().unwrap();
    let object = area.object(MediaType::Files, id()).unwrap();
    let text = format!("{text}{moxyd:?}{area:?}{object:?}{:?}", object.orig());
    assert!(!text.contains(SECRET) && !text.contains("2, 2"), "{text}");
}

#[test]
fn everything_can_be_shared() {
    fn check<T: Clone + Send + Sync + 'static>() {}
    check::<Moxyd>();
    check::<moxyd_sdk::Bucket>();
    check::<moxyd_sdk::Area>();
    check::<ReadArea>();
    check::<moxyd_sdk::Object>();
    check::<moxyd_sdk::Url>();
}
