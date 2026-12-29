use super::*;

const OTHER_USER: Place = Some(("users", Some("124")));

fn unauthorized<T>(result: &Result<T>) -> bool {
    matches!(result, Err(Error::Unauthorized(_)))
}

fn forbidden<T>(result: &Result<T>) -> bool {
    matches!(result, Err(Error::Forbidden))
}

fn not_found<T>(result: &Result<T>) -> bool {
    matches!(result, Err(Error::NotFound))
}

fn object(place: Place, media: MediaType, created: u64) -> ObjectId {
    let time = uuid::Timestamp::from_unix(uuid::NoContext, created, 0);
    ObjectId {
        bucket: BUCKET.into(),
        tenant: tenant(place),
        media,
        id: uuid::Uuid::new_v7(time),
    }
}

/// The query of a signed URL.
pub fn sign(signer: &Signer, object: &ObjectId, name: UrlName, now: u64) -> String {
    let urls = Urls::new(&[(
        BUCKET,
        &moxyd_auth::PublicUrl {
            base: "https://media.example.com".into(),
            with_moxyd: true,
        },
    )])
    .unwrap();
    let url = urls.build(object, name).unwrap();
    let signed = signer.sign_url(&url, HOUR, at(now)).unwrap();
    signed.split_once('?').unwrap().1.into()
}

struct Kind {
    query: String,
    cookie: Option<String>,
}

/// Every kind of credentials for an image of user 123, and what `open` and
/// `exists` say.
#[tokio::test]
async fn reading() {
    #[derive(Debug, PartialEq)]
    enum Is {
        Ok,
        Unauthorized,
        Forbidden,
    }
    use Is::{Forbidden, Ok as Allowed, Unauthorized};

    let env = Env::new();
    let small = || UrlName::Variant("lazy".into());
    let image = object(USER, MediaType::Images, NOW);
    let public = object(PUBLIC, MediaType::Images, NOW);
    let stranger = Signer::new("app", secret(9)).unwrap();
    let limited = Signer::new("other", secret(2)).unwrap();
    let old = NOW - 3 * 3600;
    let write = env.upload_token(&area(USER, MediaType::Images), None);
    let delete = Deletion {
        bucket: BUCKET.into(),
        scope: scope(tenant(USER).as_ref()),
    };
    let delete = env.signer.delete_token(&delete, ms(60_000), at(NOW));

    let cookie = |cookie: String| Kind {
        query: String::new(),
        cookie: Some(cookie),
    };
    // The cookie would be enough on its own.
    let query = |query: String| Kind {
        query,
        cookie: Some(env.cookie(USER)),
    };
    let sign = |signer, object, name, now| query(sign(signer, object, name, now));

    for (name, kind, open, exists) in [
        ("cookie", cookie(env.cookie(USER)), Allowed, Allowed),
        (
            "no cookie",
            Kind {
                query: "a=1".into(),
                cookie: None,
            },
            Unauthorized,
            Unauthorized,
        ),
        ("garbage", cookie("abc".into()), Unauthorized, Unauthorized),
        (
            "expired cookie",
            cookie(read_token(&env.signer, USER, old)),
            Unauthorized,
            Unauthorized,
        ),
        (
            "forged cookie",
            cookie(read_token(&stranger, USER, NOW)),
            Unauthorized,
            Unauthorized,
        ),
        ("write token", cookie(write), Unauthorized, Unauthorized),
        (
            "delete token",
            cookie(delete.unwrap()),
            Unauthorized,
            Unauthorized,
        ),
        (
            "cookie of another user",
            cookie(env.cookie(OTHER_USER)),
            Forbidden,
            Forbidden,
        ),
        (
            "issuer without this tenant",
            cookie(read_token(&limited, USER, NOW)),
            Forbidden,
            Forbidden,
        ),
        // From here on the cookie is valid, but a signature is never ignored. None
        // of these is one for `exists`.
        (
            "signature",
            sign(&env.signer, &image, small(), NOW),
            Allowed,
            Unauthorized,
        ),
        (
            "signature for all variants",
            sign(&env.signer, &image, UrlName::Template, NOW),
            Allowed,
            Unauthorized,
        ),
        (
            "signature of another name",
            sign(&env.signer, &image, UrlName::Orig, NOW),
            Unauthorized,
            Unauthorized,
        ),
        (
            "expired signature",
            sign(&env.signer, &image, small(), old),
            Unauthorized,
            Unauthorized,
        ),
        (
            "forged signature",
            sign(&stranger, &image, small(), NOW),
            Unauthorized,
            Unauthorized,
        ),
        (
            "signature of an issuer without this tenant",
            sign(&limited, &image, small(), NOW),
            Forbidden,
            Unauthorized,
        ),
        (
            "broken signature",
            query("sig=".into()),
            Unauthorized,
            Unauthorized,
        ),
    ] {
        let credentials = Credentials {
            query: &kind.query,
            // Never looked at.
            upload_token: Some("abc"),
            cookies: kind.cookie.iter().map(String::as_str).collect(),
        };
        let sort = |err: Option<Error>| match err {
            None => Allowed,
            Some(Error::Unauthorized(_)) => Unauthorized,
            Some(Error::Forbidden) => Forbidden,
            Some(err) => panic!("{name}: {err}"),
        };

        let opened = env.core.open(&path(&image, "lazy"), &credentials, &[]);
        let by = opened.as_ref().ok().map(Found::grant);
        assert_eq!(sort(opened.err()), open, "{name}");
        if open == Allowed {
            let signed = kind.query.contains("sig=");
            let expected = match signed {
                true => GrantedBy::SignedUrl,
                false => GrantedBy::Token,
            };
            assert_eq!(by, Some(expected), "{name}");
        }
        let result = env.core.exists(&image, &credentials).await;
        assert_eq!(sort(result.err()), exists, "{name}");

        // Nothing is checked for a public object.
        let opened = env.core.open(&path(&public, "lazy"), &credentials, &[]);
        assert_eq!(opened.unwrap().grant(), GrantedBy::Public, "{name}");
        assert!(!env.core.exists(&public, &credentials).await.unwrap());
    }

    // A signature for `exists` is enough, and good for nothing else.
    let other = object(OTHER_USER, MediaType::Images, NOW);
    let signed = |signer: &Signer, now| signer.sign_exists(&image, HOUR, at(now)).unwrap();
    for (name, query, expected) in [
        ("valid", signed(&env.signer, NOW), Allowed),
        ("expired", signed(&env.signer, old), Unauthorized),
        ("forged", signed(&stranger, NOW), Unauthorized),
        (
            "issuer without this tenant",
            signed(&limited, NOW),
            Forbidden,
        ),
    ] {
        let credentials = Credentials {
            query: &query,
            ..Default::default()
        };
        let result = env.core.exists(&image, &credentials).await;
        let result = match result {
            Ok(exists) => {
                assert!(!exists);
                Allowed
            }
            Err(Error::Unauthorized(_)) => Unauthorized,
            Err(Error::Forbidden) => Forbidden,
            Err(err) => panic!("{name}: {err}"),
        };
        assert_eq!(result, expected, "{name}");
        assert!(unauthorized(&env.core.exists(&other, &credentials).await));
        for file in ["lazy", "_orig"] {
            let opened = env.core.open(&path(&image, file), &credentials, &[]);
            assert!(unauthorized(&opened), "{name}");
        }
    }
}

#[tokio::test]
async fn several_cookies() {
    let env = Env::new();
    let path = path(&object(USER, MediaType::Files, NOW), "_orig");
    let (valid, other) = (env.cookie(USER), env.cookie(OTHER_USER));
    let expired = read_token(&env.signer, USER, NOW - 7200);
    let open = |cookies: &[&str]| {
        let credentials = Credentials {
            cookies: cookies.into(),
            ..Default::default()
        };
        env.core.open(&path, &credentials, &[])
    };

    for cookies in [
        &[&valid[..], &other, &expired, "abc"][..],
        &["abc", &expired, &other, &valid],
    ] {
        assert!(open(cookies).is_ok());
    }
    assert!(forbidden(&open(&["abc", &other, &expired])));
    assert!(unauthorized(&open(&["abc", &expired])));
    assert!(matches!(open(&[]), Err(Error::Unauthorized(None))));

    // The reason is there for the log, but not in the text.
    let err = open(&[&expired]).unwrap_err();
    assert!(!err.to_string().contains("expired"));
    let source = std::error::Error::source(&err).unwrap().to_string();
    assert!(source.contains("expired"), "{source}");
}

#[tokio::test]
async fn uploading() {
    let env = Env::new();
    let images = area(USER, MediaType::Images);
    let token = |area: &UploadPath| env.upload_token(area, None);
    let (stranger, limited) = (
        Signer::new("app", secret(9)).unwrap(),
        Signer::new("other", secret(2)).unwrap(),
    );
    let foreign = |signer: &Signer, now| {
        let upload = Upload {
            bucket: BUCKET.into(),
            scope: scope(images.tenant.as_ref()),
            media: MediaType::Images,
            max_size: None,
        };
        signer.write_token(&upload, HOUR, at(now)).unwrap()
    };
    let upload = |area: UploadPath, token: Option<String>| {
        // Neither a cookie nor a signature helps.
        let cookie = env.cookie(USER);
        let core = env.core.clone();
        async move {
            let credentials = Credentials {
                query: "sig=a",
                upload_token: token.as_deref(),
                cookies: vec![&cookie],
            };
            let body = stream::iter([Ok(png(9, 9).into())]);
            core.upload(&area, &credentials, None, body).await
        }
    };

    env.break_storage(|_, _| Action::Fail);
    for (name, token) in [
        ("none", None),
        ("read token", Some(env.cookie(USER))),
        ("expired", Some(foreign(&env.signer, NOW - 7200))),
        ("forged", Some(foreign(&stranger, NOW))),
    ] {
        let result = upload(images.clone(), token).await;
        assert!(unauthorized(&result), "{name}");
    }
    for (name, token) in [
        ("another user", token(&area(OTHER_USER, MediaType::Images))),
        ("another type", token(&area(USER, MediaType::Files))),
        ("no tenant", token(&area(None, MediaType::Images))),
        ("issuer without this tenant", foreign(&limited, NOW)),
    ] {
        let result = upload(images.clone(), Some(token)).await;
        assert!(forbidden(&result), "{name}");
    }
    // Also in public places.
    let public = area(PUBLIC, MediaType::Images);
    assert!(unauthorized(&upload(public.clone(), None).await));
    assert_eq!(env.take_calls(), []);

    env.repair_storage();
    for area in [images, public, area(None, MediaType::Images)] {
        let token = token(&area);
        upload(area, Some(token)).await.unwrap();
    }
}

#[tokio::test]
async fn places_that_do_not_exist() {
    let env = Env::new();
    env.break_storage(|_, _| Action::Fail);
    let valid = object(USER, MediaType::Images, NOW);
    let with = |change: &dyn Fn(&mut ObjectId)| {
        let mut object = valid.clone();
        change(&mut object);
        object
    };
    let value =
        |value: Option<&str>| with(&|o| o.tenant.as_mut().unwrap().value = value.map(Into::into));

    // Without credentials: the place is checked first.
    for object in [
        with(&|o| o.bucket = "other".into()),
        with(&|o| o.tenant.as_mut().unwrap().name = "other".into()),
        value(None),
        value(Some("")),
        // Longer than the pattern.
        value(Some("123456789012345678901")),
        // The pattern allows it, a path does not.
        value(Some("1/2")),
        value(Some("..")),
        with(&|o| o.tenant = tenant(Some(("public", Some("1"))))),
    ] {
        let none = Credentials::default();
        let result = env.core.open(&path(&object, "lazy"), &none, &[]);
        assert!(not_found(&result), "{object:?}");
        assert!(not_found(&env.core.exists(&object, &none).await));
        let area = UploadPath {
            bucket: object.bucket,
            tenant: object.tenant,
            media: object.media,
        };
        let result = env.core.upload(&area, &none, None, stream::empty()).await;
        assert!(not_found(&result), "{area:?}");
    }

    // With valid credentials.
    for name in ["other", "lazy.gif", "lazy.", "_meta"] {
        assert!(not_found(&env.open(&valid, name, USER, &[])), "{name}");
    }
    let template = ObjectPath {
        object: object(PUBLIC, MediaType::Images, NOW),
        name: UrlName::Template,
    };
    let result = env.core.open(&template, &Credentials::default(), &[]);
    assert!(not_found(&result));
    let not_v7 = with(&|o| o.id = uuid::Uuid::nil());
    assert!(not_found(&env.open(&not_v7, "lazy", USER, &[])));
    let file = object(USER, MediaType::Files, NOW);
    assert!(not_found(&env.open(&file, "lazy", USER, &[])));
    assert!(env.open(&file, "_orig", USER, &[]).is_ok());

    // `serve_orig` counts only for images.
    assert!(env.open(&valid, "_orig", USER, &[]).is_ok());
    let hidden = object(None, MediaType::Images, NOW);
    assert!(not_found(&env.open(&hidden, "_orig", None, &[])));
    assert!(env.open(&hidden, "lazy", None, &[]).is_ok());
    let file = object(None, MediaType::Files, NOW);
    assert!(env.open(&file, "_orig", None, &[]).is_ok());
    assert_eq!(env.take_calls(), []);

    let env = Env::with(|config| {
        let bucket = config.buckets.get_mut(BUCKET).unwrap();
        bucket.files = None;
        bucket.require_tenant = true;
    });
    assert!(not_found(&env.open(&file, "_orig", None, &[])));
    let result = env.upload(&area(USER, MediaType::Files), "a").await;
    assert!(not_found(&result));
    let result = env.upload(&area(None, MediaType::Images), png(9, 9)).await;
    assert!(matches!(result, Err(Error::BadRequest(_))));
    // Older objects stay readable.
    assert!(env.open(&hidden, "lazy", None, &[]).is_ok());
}

#[tokio::test]
async fn expiry() {
    let env = Env::new();
    let ttl = 90 * 86_400;
    let object = |created| object(USER, MediaType::Images, created);
    let open = |created, place| env.open(&object(created), "lazy", place, &[]);

    // Created `ttl` ago: this is the first second without it.
    assert!(not_found(&open(NOW - ttl, USER)));
    let last = open(NOW - ttl + 1, USER).unwrap();
    assert_eq!(last.expires_at(), Some(at(NOW + 1)));
    // Without a storage access, and only for those who may know.
    assert!(forbidden(&open(NOW - ttl, OTHER_USER)));
    // The token ends first.
    assert_eq!(open(NOW, USER).unwrap().expires_at(), Some(at(NOW) + HOUR));

    let cookie = env.cookie(USER);
    let credentials = Credentials {
        cookies: vec![&cookie],
        ..Default::default()
    };
    let exists = env.core.exists(&object(NOW - ttl), &credentials).await;
    assert!(not_found(&exists));

    // Another TTL applies to old objects at once.
    let set = |ttl| {
        env.restart(|config| {
            let bucket = config.buckets.get_mut(BUCKET).unwrap();
            bucket.tenants.get_mut("users").unwrap().access.ttl = ttl;
        })
    };
    let old = path(&object(NOW - ttl), "lazy");
    let open = |core: Core| core.open(&old, &credentials, &[]);
    assert!(open(set(None)).is_ok());
    assert!(open(set(Some(Duration::MAX))).is_ok());
    assert!(open(set(Some(100 * DAY))).is_ok());
    assert!(not_found(&open(set(Some(DAY)))));

    let public = path(&self::object(PUBLIC, MediaType::Images, 0), "lazy");
    let found = env.core.open(&public, &Credentials::default(), &[]);
    assert_eq!(found.unwrap().expires_at(), None);
}

#[test]
fn credentials_are_hidden() {
    let credentials = Credentials {
        query: "visible",
        upload_token: Some("visible"),
        cookies: vec!["visible"],
    };
    assert!(!format!("{credentials:?}").contains("visible"));
}
