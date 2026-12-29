//! `GET` and `HEAD`: headers, conditions and ranges.

use super::*;

#[tokio::test]
async fn files_and_images() {
    let env = Env::new();
    let cookie = env.cookie(SAFE, USER);
    let get = async |path: &str| env.get(path, &[("cookie", &cookie)]).await;

    let file = env.stored(SAFE, USER, "files", b"some text").await;
    let answer = get(&format!("{file}/_orig")).await;
    assert_eq!(answer.status, 200);
    assert_eq!(answer.body, b"some text");
    assert_eq!(answer.header("content-type"), "application/octet-stream");
    assert_eq!(answer.header("content-length"), "9");
    assert_eq!(answer.header("accept-ranges"), "bytes");
    let id = file.rsplit('/').next().unwrap();
    let name = answer.header("content-disposition");
    assert_eq!(name, format!("attachment; filename=\"{id}\""));
    assert_eq!(answer.header("vary"), "Origin");
    answer.assert_common(false);

    let image = env.stored(SAFE, USER, "images", png()).await;
    let answer = get(&format!("{image}/_orig")).await;
    assert_eq!(answer.body, png());
    assert_eq!(answer.header("content-type"), "image/png");
    let id = image.rsplit('/').next().unwrap();
    let name = answer.header("content-disposition");
    assert_eq!(name, format!("inline; filename=\"{id}.png\""));

    let answer = get(&format!("{image}/small.webp")).await;
    assert_eq!(answer.status, 200);
    assert_eq!(answer.header("content-type"), "image/webp");
    assert_eq!(
        answer.header("content-length"),
        answer.body.len().to_string()
    );
    assert_eq!(answer.header("content-disposition"), "");
    assert_eq!(answer.header("accept-ranges"), "");
    assert_eq!(answer.header("vary"), "Origin");

    for name in ["small.jpeg", "small.gif", "other", "other.webp"] {
        let answer = get(&format!("{image}/{name}")).await;
        answer.assert_error(404, "not_found");
    }
    // `serve_orig` is off.
    let hidden = env.stored(SAFE, "", "images", png()).await;
    let cookie = env.cookie(SAFE, "");
    let answer = env
        .get(&format!("{hidden}/_orig"), &[("cookie", &cookie)])
        .await;
    answer.assert_error(404, "not_found");
}

#[tokio::test]
async fn format_by_accept() {
    let env = Env::new();
    let path = env.stored(SAFE, PUBLIC, "images", png()).await + "/small";
    let mut etags = vec![];
    for (accept, expected) in [
        ("image/avif,image/webp,*/*;q=0.8", "image/webp"),
        ("image/png", "image/png"),
        ("image/*", "image/png"),
        ("image/webp;q=0,*/*", "image/png"),
    ] {
        let answer = env.get(&path, &[("accept", accept)]).await;
        assert_eq!(answer.header("content-type"), expected, "{accept}");
        assert_eq!(answer.header("vary"), "Accept, Origin");
        etags.push(answer.header("etag"));
    }
    assert_ne!(etags[0], etags[1]);
    assert_eq!(etags[1], etags[2]);
    // Without the header.
    assert_eq!(env.get(&path, &[]).await.header("etag"), etags[1]);
}

/// Refusals and 304 do not ask the storage.
#[tokio::test]
async fn not_modified() {
    let env = Env::new();
    let cookie = env.cookie(SAFE, USER);
    let image = env.stored(SAFE, USER, "images", jpeg()).await;
    let get = async |method: &str, name: &str, tag: &str| {
        let headers = [
            ("cookie", cookie.as_str()),
            ("if-none-match", tag),
            ("range", "bytes=0-1"),
        ];
        env.call(method, &format!("{image}/{name}"), &headers).await
    };

    for name in ["_orig", "small.webp", "same"] {
        env.repair_storage();
        let full = get("GET", name, "\"x\"").await;
        let tag = full.header("etag");
        assert!(tag.starts_with('"') && tag.ends_with('"'), "{tag}");

        env.break_storage();
        for tags in [
            &tag,
            &format!("W/{tag}"),
            &format!("\"x\", W/\"y\" , {tag}"),
        ] {
            for method in ["GET", "HEAD"] {
                let answer = get(method, name, tags).await;
                assert_eq!(answer.status, 304, "{method} {name} {tags}");
                assert!(answer.body.is_empty());
                for header in ["etag", "cache-control", "vary"] {
                    assert_eq!(answer.header(header), full.header(header), "{name}");
                }
                for header in ["content-length", "content-type", "content-range"] {
                    assert_eq!(answer.header(header), "", "{name}");
                }
                answer.assert_common(false);
            }
        }
        // These need the storage.
        for tags in ["*", "\"x\""] {
            get("GET", name, tags).await.assert_error(500, "internal");
        }
    }
    let path = format!("{image}/_orig");
    let answer = env.get(&path, &[("if-none-match", "*")]).await;
    answer.assert_error(401, "unauthorized");
}

/// The list for PNG is another one than for JPEG, so `_meta` has to be read.
#[tokio::test]
async fn not_modified_after_the_storage() {
    let env = Env::new();
    let path = env.stored(SAFE, PUBLIC, "images", png()).await + "/small";
    let tag = env.get(&path, &[]).await.header("etag");

    let answer = env.get(&path, &[("if-none-match", &tag)]).await;
    assert_eq!(answer.status, 304);
    assert_eq!(answer.header("etag"), tag);
    assert_eq!(answer.header("content-length"), "");
    env.break_storage();
    let answer = env.get(&path, &[("if-none-match", &tag)]).await;
    answer.assert_error(500, "internal");
}

#[tokio::test]
async fn ranges() {
    let env = Env::new();
    // Several chunks of the encryption.
    let data = numbers(200_000);
    let last = data.len() - 1;

    for bucket in [SAFE, OPEN] {
        let area = if bucket == SAFE { PUBLIC } else { "" };
        let path = env.stored(bucket, area, "files", &data).await + "/_orig";
        for (range, expected) in [
            ("bytes=0-0".into(), 0..=0),
            (format!("bytes={last}-"), last..=last),
            (format!("bytes={last}-{last}"), last..=last),
            ("bytes=65535-65536".into(), 65535..=65536),
            ("bytes=70000-".into(), 70000..=last),
            ("bytes=0-".into(), 0..=last),
            ("bytes=199990-999999999".into(), 199_990..=last),
            ("bytes=-1".into(), last..=last),
            ("bytes=-70000".into(), 130_000..=last),
            ("bytes=-999999999".into(), 0..=last),
        ] {
            let answer = env.get(&path, &[("range", &range)]).await;
            assert_eq!(answer.status, 206, "{range}");
            assert_eq!(answer.body, data[expected.clone()], "{range}");
            let (start, end) = (expected.start(), expected.end());
            assert_eq!(
                answer.header("content-range"),
                format!("bytes {start}-{end}/200000")
            );
            assert_eq!(
                answer.header("content-length"),
                answer.body.len().to_string()
            );
            assert_eq!(answer.header("accept-ranges"), "bytes");
        }

        for range in ["bytes=200000-", "bytes=999999999999999999999-", "bytes=-0"] {
            let answer = env.get(&path, &[("range", range)]).await;
            answer.assert_error(416, "range_not_satisfiable");
            assert_eq!(answer.header("content-range"), "bytes */200000");
        }

        for range in ["bytes=0-0,5-6", "items=0-1", "bytes=5-1", "bytes=x"] {
            let answer = env.get(&path, &[("range", range)]).await;
            assert_eq!(answer.status, 200, "{range}");
            assert_eq!(answer.body.len(), data.len());
            assert_eq!(answer.header("content-range"), "");
        }

        let etag = env.get(&path, &[]).await.header("etag");
        for (condition, status) in [
            (etag.clone(), 206),
            (format!("W/{etag}"), 200),
            ("\"x\"".into(), 200),
            ("Sun, 27 Dec 2026 07:56:41 GMT".into(), 200),
        ] {
            let headers = [("range", "bytes=1-2"), ("if-range", condition.as_str())];
            assert_eq!(env.get(&path, &headers).await.status, status, "{condition}");
        }
    }

    // Variants are always sent whole.
    let image = env.stored(SAFE, PUBLIC, "images", png()).await;
    let answer = env
        .get(&format!("{image}/small"), &[("range", "bytes=0-0")])
        .await;
    assert_eq!(answer.status, 200);
}

#[tokio::test]
async fn empty_file() {
    let env = Env::new();
    for (bucket, area) in [(SAFE, PUBLIC), (OPEN, "")] {
        let path = env.stored(bucket, area, "files", b"").await + "/_orig";
        for headers in [&[][..], &[("range", "bytes=0-")], &[("range", "bytes=-5")]] {
            let answer = env.get(&path, headers).await;
            assert_eq!(answer.status, 200, "{headers:?}");
            assert_eq!(answer.header("content-length"), "0");
            assert_eq!(answer.header("content-range"), "");
        }
        let answer = env.get(&path, &[("range", "bytes=0-5")]).await;
        answer.assert_error(416, "range_not_satisfiable");
        assert_eq!(answer.header("content-range"), "bytes */0");
    }
}

#[tokio::test]
async fn head_is_like_get() {
    let env = Env::new();
    let image = env.stored(SAFE, PUBLIC, "images", png()).await;
    let file = env.stored(SAFE, PUBLIC, "files", &numbers(1000)).await;
    for (path, headers) in [
        (format!("{file}/_orig"), &[][..]),
        (format!("{file}/_orig"), &[("range", "bytes=5-9")]),
        (format!("{file}/_orig"), &[("range", "bytes=-9")]),
        (format!("{file}/_orig"), &[("range", "bytes=5000-")]),
        (format!("{image}/_orig"), &[]),
        // First, so it is `HEAD` that makes the variant.
        (format!("{image}/small"), &[("accept", "image/webp")]),
        (format!("{image}/small.png"), &[]),
        (format!("{image}/other"), &[]),
        (format!("{image}/small?token=a&token=b"), &[]),
    ] {
        let head = env.call("HEAD", &path, headers).await;
        let get = env.get(&path, headers).await;
        assert_eq!(head.status, get.status, "{path}");
        assert_eq!(head.headers, get.headers, "{path}");
        assert!(head.body.is_empty());
        assert_eq!(get.header("content-length"), get.body.len().to_string());
    }
}

#[tokio::test]
async fn cache_control() {
    let env = Env::new();
    let max_age = |answer: &Answer| {
        let value = answer.header("cache-control");
        let age = value.strip_prefix("public, max-age=");
        age.unwrap_or_else(|| panic!("{value}"))
            .parse::<u64>()
            .unwrap()
    };

    for media in ["files", "images"] {
        for (area, expected) in [
            (USER, "private, no-cache"),
            (REVALIDATE, "public, no-cache"),
        ] {
            let path = env.stored(SAFE, area, media, png()).await + "/_orig";
            let cookie = env.cookie(SAFE, area);
            let answer = env.get(&path, &[("cookie", &cookie)]).await;
            assert_eq!(answer.header("cache-control"), expected);

            let answer = env.get(&env.sign(&path, 5 * HOUR), &[]).await;
            assert_eq!(max_age(&answer), 1000);
        }
        let path = env.stored(SAFE, PUBLIC, media, png()).await + "/_orig";
        assert_eq!(max_age(&env.get(&path, &[]).await), 1000);
    }
}

/// `max-age` never goes beyond the end of the TTL or of the signature.
#[tokio::test]
async fn cache_control_near_the_end() {
    let env = Env::with(|_, proxy| {
        let bucket = proxy.buckets.get_mut(SAFE).unwrap();
        for tenant in bucket.tenants.values_mut() {
            tenant.max_age = 365 * DAY;
        }
    });
    let max_age = |answer: &Answer| {
        assert_eq!(answer.status, 200);
        let value = answer.header("cache-control");
        let age = value.strip_prefix("public, max-age=").unwrap();
        age.parse::<u64>().unwrap()
    };

    let path = env.stored(SAFE, USER, "files", b"text").await + "/_orig";
    let signed = env.sign(&path, HOUR);
    // Rounded, so it lives up to one hour longer.
    let age = max_age(&env.get(&signed, &[]).await);
    assert!((3590..=7200).contains(&age), "{age}");

    // 100 seconds before the end of the TTL.
    set_now(&env.core, SystemTime::now() - 90 * DAY + ms(100_000));
    let upload = env.signer.write_token(
        &Upload {
            bucket: SAFE.into(),
            scope: scope(PUBLIC),
            media: MediaType::Files,
            max_size: None,
        },
        HOUR,
        SystemTime::now() - 90 * DAY,
    );
    let upload = format!("/safe/public/files?token={}", upload.unwrap());
    let answer = env.send(request("POST", &upload, &[], "text")).await;
    let id = answer.json()["id"].as_str().unwrap().to_owned();
    set_now(&env.core, SystemTime::now());
    let answer = env
        .get(&format!("/safe/public/files/{id}/_orig"), &[])
        .await;
    let age = max_age(&answer);
    assert!((90..=100).contains(&age), "{age}");
}

/// A place that only `Core` knows gets the strictest rules.
#[tokio::test]
async fn unknown_place() {
    let env = Env::with(|_, proxy| {
        let bucket = proxy.buckets.get_mut(SAFE).unwrap();
        bucket.tenants.clear();
    });
    let path = env.stored(SAFE, REVALIDATE, "files", b"text").await + "/_orig";
    let cookie = env.cookie(SAFE, REVALIDATE);
    let answer = env.get(&path, &[("cookie", &cookie)]).await;
    assert_eq!(answer.header("cache-control"), "private, no-cache");
}

#[tokio::test]
async fn tiles() {
    use OutputFormat::{Jpeg, Webp};

    let env = Env::with(|core, _| {
        let mut zoom = variant(&[Webp, Jpeg], &[Webp, Jpeg]);
        for output in zoom.outputs.values_mut().flatten() {
            output.transform = TransformConfig::default();
            output.tiles = Some(128);
        }
        let images = core.buckets.get_mut(SAFE).unwrap().images.as_mut();
        images.unwrap().variants.insert("zoom".into(), zoom);
    });
    let uploaded = env.upload(SAFE, PUBLIC, "images", jpeg()).await.json();
    let zoom = &uploaded["variants"]["zoom"];
    assert_eq!(zoom["formats"], serde_json::json!(["webp", "jpeg"]));
    assert_eq!(zoom["tiles"]["size"], 128);
    assert_eq!(zoom["tiles"]["width"], uploaded["width"]);
    assert_eq!(uploaded["variants"]["small"].get("tiles"), None);

    let id = uploaded["id"].as_str().unwrap();
    let image = format!("/safe/public/images/{id}");
    let answer = env.get(&format!("{image}/zoom.json"), &[]).await;
    assert_eq!(answer.status, 200);
    assert_eq!(answer.header("content-type"), "application/json");
    assert_eq!(answer.header("vary"), "Origin");
    assert_eq!(answer.json(), *zoom);
    answer.assert_common(false);
    let tag = answer.header("etag");
    let same = [("if-none-match", tag.as_str())];
    let answer = env.get(&format!("{image}/zoom.json"), &same).await;
    assert_eq!(answer.status, 304);

    for (name, accept, mime, vary) in [
        ("zoom@0_0_0.webp", "", "image/webp", "Origin"),
        ("zoom@0_0_0", "image/webp", "image/webp", "Accept, Origin"),
        ("zoom@0_0_0", "", "image/jpeg", "Accept, Origin"),
    ] {
        let path = format!("{image}/{name}");
        let headers = [("accept", accept), ("range", "bytes=0-1")];
        let answer = env.get(&path, &headers).await;
        assert_eq!(answer.status, 200, "{name}");
        assert_eq!(answer.header("content-type"), mime, "{name}");
        assert_eq!(answer.header("vary"), vary, "{name}");
        let length = answer.body.len().to_string();
        assert_eq!(answer.header("content-length"), length);

        // Without the storage, because the ETag is known.
        let tag = answer.header("etag");
        env.break_storage();
        let headers = [("accept", accept), ("if-none-match", &tag)];
        assert_eq!(env.get(&path, &headers).await.status, 304, "{name}");
        env.repair_storage();
    }
    for name in [
        "zoom",
        "zoom.webp",
        "zoom@0_1_0",
        "zoom@9_0_0",
        "zoom@00_0_0",
        "zoom@0_0",
        "small@0_0_0",
        "small.json",
    ] {
        let answer = env.get(&format!("{image}/{name}"), &[]).await;
        answer.assert_error(404, "not_found");
    }
}
