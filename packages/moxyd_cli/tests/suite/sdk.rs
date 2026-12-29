//! `config sdk`, and `moxyd_sdk` with its result against the real server.

use std::{
    convert::Infallible,
    time::{Duration, Instant},
};

use bytes::Bytes;
use futures::{StreamExt, stream};
use moxyd_sdk::{Area, Config, Error, MediaType, Moxyd, Op, Secret, Settings, Uuid};

use crate::support::*;

const HOUR: Duration = Duration::from_secs(3600);
const PHOTO: &[u8] = include_bytes!("../../../moxyd_image/tests/fixtures/progressive.jpg");
const NOTE: &str = "the SDK also needs the secret of the key `app-1`\n";

fn config(env: &Env, issuer: &str) -> Config {
    let output = env.run(&["config", "sdk", issuer]);
    assert_eq!(output.code, 0, "{}", output.stderr);
    Config::from_json(&output.stdout).unwrap()
}

fn settings(server: &Server, config: Config, secret: &str) -> Settings {
    Settings {
        config,
        secret: Secret::from_base64(secret).unwrap(),
        cookie_domain: None,
        endpoint: Some(format!("http://{}", server.address)),
    }
}

/// The backend `app`.
fn sdk(env: &Env, server: &Server, change: impl FnOnce(&mut Settings)) -> Moxyd {
    let mut settings = settings(server, config(env, "app"), SECRETS[1].1);
    change(&mut settings);
    Moxyd::new(settings).unwrap()
}

fn user(moxyd: &Moxyd, id: &str) -> Area {
    let bucket = moxyd.bucket("my-bucket").unwrap();
    bucket.tenant_value("users", id).unwrap()
}

/// The header for a request, from the value of `Set-Cookie`.
fn cookie(set_cookie: &str) -> String {
    format!("Cookie: {}\r\n", set_cookie.split_once(';').unwrap().0)
}

fn new_id(answer: &serde_json::Value) -> Uuid {
    answer["id"].as_str().unwrap().parse().unwrap()
}

#[test]
fn config_of_a_backend() {
    let mut env = Env::new();
    let output = env.run(&["config", "sdk", "app"]);
    assert_eq!((output.code, &*output.stderr), (0, NOTE));
    for (_, secret) in SECRETS {
        assert!(!output.stdout.contains(secret));
    }
    assert!(output.stdout.ends_with("}\n") && !output.stdout.ends_with("\n\n"));
    // Only its own places.
    let other = config(&env, "other");
    assert_eq!(other.buckets.keys().collect::<Vec<_>>(), ["family"]);
    assert_eq!(other.key_id, "other-1");

    // Without the secrets of the installation.
    env.unset_all();
    env.error(2, &["config", "sdk", "app"]);
    let same = env.run(&["config", "sdk", "app", "--no-env"]);
    assert_eq!((same.code, same.stdout), (0, output.stdout));

    let mut full = Env::with(&examples()[0]);
    full.unset_all();
    let output = full.run(&["config", "sdk", "backend", "--no-env"]);
    assert_eq!(output.code, 0, "{}", output.stderr);
    let config = Config::from_json(&output.stdout).unwrap();
    let bucket = &config.buckets["my-bucket"];
    let variants: Vec<_> = bucket.images.as_ref().unwrap().variants.keys().collect();
    assert_eq!(variants, ["optimized", "small"]);
    // The backend has no rule for `public`.
    let tenants: Vec<_> = bucket.tenants.iter().collect();
    let [(name, users)] = tenants[..] else {
        panic!("{tenants:?}");
    };
    assert_eq!(name, "users");
    assert_eq!(users.place.ops, [Op::Read, Op::ReadUrl, Op::Write]);
    assert!(users.place.serve_orig && !users.place.read_any);
    assert_eq!(users.parameter.as_ref().unwrap().pattern, "[0-9]{1,20}");
}

#[test]
fn mistakes() {
    let second_key = format!(", {{ id: app-2, secret: \"{}\" }}]", SECRETS[2].1);
    let env = Env::with(
        &CONFIG
            .replacen(
                "secret: \"${APP_SECRET}\" }]",
                &format!("secret: \"${{APP_SECRET}}\" }}{second_key}"),
                1,
            )
            .replace("OTHER_SECRET", "MASTER_KEY"),
    );
    for (args, expected) in [
        (&["nobody"][..], "no issuer `nobody`, only `app`, `other`"),
        (&["app"], "choose one with `--key`: `app-1`, `app-2`"),
        (
            &["app", "--key", "other-1"],
            "no key `other-1`, only `app-1`, `app-2`",
        ),
    ] {
        let err = env.error(2, &[&["config", "sdk"], args].concat());
        assert!(err.contains(expected), "{err}");
    }
    let output = env.run(&["config", "sdk", "app", "--key", "app-2"]);
    assert_eq!(Config::from_json(&output.stdout).unwrap().key_id, "app-2");

    let allow = "allow: [{ bucket: family, no_tenant: true, ops: [write] }]";
    let env = Env::with(&CONFIG.replace(allow, "allow: []"));
    let err = env.error(2, &["config", "sdk", "other"]);
    assert!(err.contains("`other` has no rules"), "{err}");

    for (from, to) in [
        ("ttl: 90d", "ttl: \"${MISSING}\""),
        ("[0-9]{1,20}", "${MISSING}"),
        ("base: https://media.example.com", "base: \"${MISSING}\""),
    ] {
        let env = Env::with(&CONFIG.replace(from, to));
        let err = env.error(2, &["config", "sdk", "app", "--no-env"]);
        assert!(err.contains("`MISSING`"), "{err}");
        assert!(!err.contains("STORAGE"), "{err}");
    }
}

/// The example of the spec of the SDK.
#[tokio::test(flavor = "multi_thread")]
async fn avatar() {
    let env = Env::with(&CONFIG.replace(
        "    storage: main\n    files: { enabled: true, unknown: allow }\n    tenants:",
        "    storage: main\n    files: { enabled: true, unknown: allow }\n    images: { enabled: true, serve_orig: true, variants: { small: { width: 10, mode: sync, formats: { \"*\": [jpeg, webp] } } } }\n    tenants:",
    ));
    let server = env.serve();
    let moxyd = sdk(&env, &server, |_| {});
    moxyd.check_connection().await.unwrap();
    let area = user(&moxyd, "1");
    let images = MediaType::Images;

    let url = area.upload_url(images, Some(10 << 20), 5 * Duration::from_secs(60));
    let url = url.unwrap();
    let answer = server.upload(&url, PHOTO);
    // Works once: the same answer, and nothing new.
    let again = server.request("POST", &url, "", PHOTO);
    assert_eq!(again.status, 200);
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&again.body).unwrap(),
        answer
    );

    let id = new_id(&answer);
    let avatar = area.object(images, id).unwrap();
    assert!(avatar.exists().await.unwrap());
    let template = answer["url_template"].as_str().unwrap();
    assert_eq!(area.object_from_url(template, images).unwrap(), avatar);
    assert_eq!(avatar.template().unwrap().as_str(), template);
    assert_eq!(avatar.orig().unwrap().as_str(), answer["orig"]);

    // Of another user, the id leads to nothing and the template is refused.
    let other = user(&moxyd, "2");
    assert!(!other.object(images, id).unwrap().exists().await.unwrap());
    let err = other.object_from_url(template, images).unwrap_err();
    assert!(matches!(err, Error::OtherPlace));

    let own = cookie(&moxyd.cookie([&area], HOUR).unwrap());
    let others = cookie(&moxyd.cookie([&other], HOUR).unwrap());
    let both = cookie(&moxyd.cookie([&other, &area], HOUR).unwrap());
    let bucket = moxyd.bucket("my-bucket").unwrap();
    let whole = cookie(&moxyd.cookie([bucket.whole().unwrap()], HOUR).unwrap());
    let users = bucket.whole_tenant("users").unwrap();
    let users = cookie(&moxyd.cookie([users], HOUR).unwrap());
    for url in [
        avatar.variant("small").unwrap(),
        avatar.variant("small.webp").unwrap(),
        avatar.orig().unwrap(),
    ] {
        for (cookie, status) in [
            (&*own, 200),
            (&both, 200),
            (&whole, 200),
            (&users, 200),
            (&others, 403),
            ("", 401),
        ] {
            assert_eq!(server.get(url.as_str(), cookie).status, status, "{url}");
        }
        let signed = url.signed(24 * HOUR).unwrap();
        assert_eq!(server.get(&signed, "").status, 200);
        assert_eq!(server.get(&url.signed(167 * HOUR).unwrap(), "").status, 200);
    }
    let signed = avatar.template().unwrap().signed(HOUR).unwrap();
    let signed = signed.replace("{variant}", "small.jpeg");
    assert_eq!(server.get(&signed, "").status, 200);

    // Public: without a signature.
    let public = bucket.tenant("public").unwrap();
    let url = public.upload_url(MediaType::Files, None, HOUR).unwrap();
    let file = new_id(&server.upload(&url, PDF));
    let file = public.object(MediaType::Files, file).unwrap();
    assert!(file.exists().await.unwrap());
    let url = file.orig().unwrap().signed(HOUR).unwrap();
    assert_eq!(server.get(&url, "").body, PDF);

    let url = area
        .reusable_upload_url(MediaType::Files, None, HOUR)
        .unwrap();
    let ids = [(); 2].map(|()| new_id(&server.upload(&url, PDF)));
    assert_ne!(ids[0], ids[1]);
}

/// The backend sends the file itself.
#[tokio::test(flavor = "multi_thread")]
async fn uploads() {
    let env = Env::with(&CONFIG.replace(
        "    files: { enabled: true, unknown: allow }\n    images:",
        "    files: { enabled: true, max_size: 10MiB, allow: [pdf] }\n    images:",
    ));
    let server = env.serve();
    let moxyd = sdk(&env, &server, |_| {});
    let area = moxyd.bucket("family").unwrap().no_tenant().unwrap();
    let (files, images) = (MediaType::Files, MediaType::Images);

    // The same JSON as moxyd, except for the id.
    for (media, data) in [(files, PDF), (images, PHOTO)] {
        let url = area.upload_url(media, None, HOUR).unwrap();
        let answer = server.upload(&url, data);
        let id = answer["id"].as_str().unwrap().to_owned();
        let parts = || {
            stream::iter(data.chunks(1000))
                .map(|part| Ok::<_, Infallible>(Bytes::copy_from_slice(part)))
        };
        for uploaded in [
            area.upload(media).send(parts()).await.unwrap(),
            area.upload(media)
                .size(data.len() as u64)
                .send(parts())
                .await
                .unwrap(),
            area.upload(media)
                .send_bytes(Bytes::from_static(data))
                .await
                .unwrap(),
        ] {
            assert!(uploaded.object.exists().await.unwrap());
            let json = serde_json::to_string(&uploaded).unwrap();
            let json = json.replace(&uploaded.object.id().to_string(), &id);
            let json: serde_json::Value = serde_json::from_str(&json).unwrap();
            assert_eq!(json, answer);
            let url = uploaded.object.orig().unwrap().signed(HOUR).unwrap();
            assert_eq!(server.get(&url, "").body, data);
        }
    }

    // Refused, in the middle of a stream that has not ended.
    let before = files_in(&env);
    let part = |data: &'static [u8]| Ok::<_, Infallible>(Bytes::from_static(data));
    let zeros = Bytes::from(vec![0; 1 << 20]);
    let large = stream::iter([part(PDF)]).chain(stream::repeat_with(move || Ok(zeros.clone())));
    let text = stream::iter([part(&[b'a'; 100_000]), part(b"a")]).chain(stream::pending());
    let broken = stream::iter([part(&PHOTO[..20])]);
    for (result, status, error) in [
        (area.upload(files).send(large).await, 413, "too_large"),
        (area.upload(files).send(text).await, 415, "type_not_allowed"),
        (area.upload(images).send(broken).await, 422, "invalid_image"),
        (
            area.upload(files).max_size(3).send_bytes(PDF.into()).await,
            413,
            "too_large",
        ),
        (
            area.upload(files)
                .size(100 << 20)
                .send(stream::iter([part(PDF)]).chain(stream::pending()))
                .await,
            413,
            "too_large",
        ),
    ] {
        match result.unwrap_err() {
            Error::Refused(refusal) => {
                assert_eq!((refusal.status, &*refusal.error), (status, error));
            }
            err => panic!("{error}: {err:?}"),
        }
    }

    // Always, and at once, although the stream is still being sent.
    for _ in 0..10 {
        let zeros = Bytes::from(vec![0; 1 << 20]);
        let large = stream::repeat_with(move || Ok::<_, Infallible>(zeros.clone()));
        let large = stream::iter([part(PDF)]).chain(large);
        let begin = Instant::now();
        let result = area.upload(files).max_size(1 << 20).send(large).await;
        assert!(matches!(result, Err(Error::Refused(_))), "{result:?}");
        assert!(begin.elapsed() < Duration::from_secs(1));
    }

    // An error instead of the end.
    for size in [None, Some(PDF.len() as u64)] {
        let mut upload = area.upload(files);
        if let Some(size) = size {
            upload = upload.size(size);
        }
        let body = stream::iter([Ok(Bytes::from_static(PDF)), Err("infected")]);
        let err = upload.send(body).await.unwrap_err();
        assert!(matches!(err, Error::Body(_)));
    }
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(files_in(&env), before);
}

/// What was given out before the server ended still works after it: objects, URLs,
/// cookies and write tokens. A backend stores only ids.
#[tokio::test(flavor = "multi_thread")]
async fn after_a_restart() {
    let env = Env::new();
    let (files, images) = (MediaType::Files, MediaType::Images);
    let places = |moxyd: &Moxyd| {
        // Encrypted, and not encrypted.
        let family = moxyd.bucket("family").unwrap().no_tenant().unwrap();
        (family, user(moxyd, "1"))
    };
    let all_files = || crate::support::files(&env.path("storage"));

    let server = env.serve();
    let moxyd = sdk(&env, &server, |_| {});
    let (family, user) = places(&moxyd);
    let photo_url = family.upload_url(images, None, HOUR).unwrap();
    let photo = server.upload(&photo_url, PHOTO);
    let note_url = user.upload_url(files, None, HOUR).unwrap();
    let note = server.upload(&note_url, PDF);
    let unused_url = family.upload_url(images, None, HOUR).unwrap();
    let (photo_id, note_id) = (new_id(&photo), new_id(&note));

    let object = family.object(images, photo_id).unwrap();
    let preview = object.variant("preview").unwrap();
    let signed_preview = preview.signed(HOUR).unwrap();
    // Made now, and stored in the background.
    let made = server.get(&signed_preview, "").body;
    assert!(made.starts_with(b"\xff\xd8"));
    let signed_photo = object.orig().unwrap().signed(HOUR).unwrap();
    let cookie = cookie(&moxyd.cookie([&family], HOUR).unwrap());
    let note_object = user.object(files, note_id).unwrap();
    let signed_note = note_object.orig().unwrap().signed(HOUR).unwrap();

    let (code, output) = server.stop();
    assert_eq!(code, 0, "{output}");
    let mut stored = all_files();
    // The second time, it is killed.
    for _ in 0..2 {
        let server = env.serve();
        assert!(all_files() == stored, "the start has changed something");

        assert_eq!(server.get(&signed_photo, "").body, PHOTO);
        assert_eq!(
            server.get(object.orig().unwrap().as_str(), &cookie).body,
            PHOTO
        );
        assert_eq!(server.get(&signed_note, "").body, PDF);
        assert_eq!(server.get(&signed_preview, "").body, made);
        // Another address, and the ids from the database.
        let moxyd = sdk(&env, &server, |_| {});
        moxyd.check_connection().await.unwrap();
        let (family, user) = places(&moxyd);
        for object in [family.object(images, photo_id), user.object(files, note_id)] {
            assert!(object.unwrap().exists().await.unwrap());
        }

        // The same answers, and nothing is stored again.
        for (url, data, answer) in [(&photo_url, PHOTO, &photo), (&note_url, PDF, &note)] {
            let again = server.request("POST", url, "", data);
            assert_eq!(again.status, 200);
            let json: serde_json::Value = serde_json::from_slice(&again.body).unwrap();
            assert_eq!(json, *answer);
        }
        assert!(all_files() == stored, "something was stored again");

        // Tokens that were not used still work, once.
        let first = server.request("POST", &unused_url, "", PHOTO);
        assert!([200, 201].contains(&first.status));
        let id = new_id(&serde_json::from_slice(&first.body).unwrap());
        assert_ne!(id, photo_id);
        assert!(family.object(images, id).unwrap().exists().await.unwrap());
        stored = all_files();
    }
}

fn files_in(env: &Env) -> usize {
    files(&env.path("storage/moxyd_data")).len()
}

/// What the SDK refuses, moxyd refuses too: tried with a config that allows more
/// than the rules of moxyd.
#[tokio::test(flavor = "multi_thread")]
async fn moxyd_has_the_last_word() {
    let env = Env::new();
    let server = env.serve();
    let all = [Op::Read, Op::ReadUrl, Op::Write, Op::WriteMany];

    let mut config = config(&env, "other");
    let family = config.buckets.get_mut("family").unwrap();
    let place = family.no_tenant.as_mut().unwrap();
    place.ops = all.into();
    place.read_any = true;
    let other = Moxyd::new(settings(&server, config, SECRETS[2].1)).unwrap();
    let area = other.bucket("family").unwrap().no_tenant().unwrap();
    let files = MediaType::Files;
    let uploaded = area.upload(files).send_bytes(PDF.into()).await.unwrap();
    let url = uploaded.object.orig().unwrap();
    let signed = url.signed(HOUR).unwrap();
    assert_eq!(server.get(&signed, "").status, 403);
    let whole = other.bucket("family").unwrap().whole().unwrap();
    for cookies in [other.cookie([&area], HOUR), other.cookie([whole], HOUR)] {
        let cookie = cookie(&cookies.unwrap());
        assert_eq!(server.get(url.as_str(), &cookie).status, 403);
    }
    let many = area.reusable_upload_url(files, None, HOUR).unwrap();
    assert_eq!(server.request("POST", &many, "", PDF).status, 403);

    let moxyd = sdk(&env, &server, |settings| {
        let config = &mut settings.config;
        config.max_lifetime = Default::default();
        let bucket = config.buckets.get_mut("my-bucket").unwrap();
        bucket.images = Some(Default::default());
        let users = bucket.tenants.get_mut("users").unwrap();
        users.parameter.as_mut().unwrap().pattern = ".*".into();
        users.place.serve_orig = true;
        let users = users.clone();
        bucket.tenants.insert("unknown".into(), users);
        let family = config.buckets.get_mut("family").unwrap();
        let variants = &mut family.images.as_mut().unwrap().variants;
        variants.insert("unknown".into(), vec!["jpeg".into()]);
    });
    let post = |area: &Area, media, lifetime| {
        let url = area.upload_url(media, None, lifetime).unwrap();
        server.request("POST", &url, "", PDF).status
    };
    assert_eq!(post(&user(&moxyd, "1"), files, HOUR), 201);
    assert_eq!(post(&user(&moxyd, "1"), files, 2 * HOUR), 401);
    assert_eq!(post(&user(&moxyd, "a"), files, HOUR), 404);
    assert_eq!(post(&user(&moxyd, "1"), MediaType::Images, HOUR), 404);
    let bucket = moxyd.bucket("my-bucket").unwrap();
    let unknown = bucket.tenant_value("unknown", "1").unwrap();
    assert!([403, 404].contains(&post(&unknown, files, HOUR)));
    let family = moxyd.bucket("family").unwrap().no_tenant().unwrap();
    let image = family.upload(MediaType::Images);
    let image = image.send_bytes(PHOTO.into()).await.unwrap().object;
    let get = |url: String| server.get(&url, "").status;
    let url = |name: &str| image.variant(name).unwrap().signed(HOUR).unwrap();
    assert_eq!(get(url("preview")), 200);
    assert_eq!(get(url("unknown")), 404);
    let long = image
        .variant("preview")
        .unwrap()
        .signed(168 * HOUR)
        .unwrap();
    assert_eq!(get(long), 401);
    let cookie = cookie(&moxyd.cookie([&family], 25 * HOUR).unwrap());
    let url = image.variant("preview").unwrap();
    assert_eq!(server.get(url.as_str(), &cookie).status, 401);

    // A wrong secret shows at the start.
    let wrong = sdk(&env, &server, |settings| {
        settings.secret = Secret::from_base64(SECRETS[0].1).unwrap();
    });
    let err = wrong.check_connection().await.unwrap_err().to_string();
    assert!(err.contains("wrong secret for key `app-1`"), "{err}");
    let area = user(&wrong, "1");
    let err = area.upload(files).send_bytes(PDF.into()).await.unwrap_err();
    assert!(matches!(err, Error::InvalidConfig(_)), "{err}");
}

/// A scan in tiles: what a page gets is enough to show it.
#[tokio::test(flavor = "multi_thread")]
async fn tiles_of_a_scan() {
    const SCAN: &[u8] = include_bytes!("../../../moxyd_image/tests/fixtures/tiff/lzw_strips.tif");

    let env = Env::with(&CONFIG.replace(
        "      variants:\n",
        "      max_size: { tiff: 100MiB, \"*\": 20MiB }\n      variants:\n        zoom: { tiles: 128, mode: default_sync, formats: { \"*\": [webp] } }\n",
    ));
    let server = env.serve();
    let moxyd = sdk(&env, &server, |_| {});
    let area = moxyd.bucket("family").unwrap().no_tenant().unwrap();

    let uploaded = area.upload(MediaType::Images);
    let uploaded = uploaded.send_bytes(SCAN.into()).await.unwrap();
    assert_eq!(uploaded.content_type, "image/tiff");
    let zoom = &uploaded.image.as_ref().unwrap().variants["zoom"];
    let tiles = zoom.tiles.unwrap();
    assert_eq!((tiles.size, tiles.max_zoom), (128, 0));
    assert_eq!((tiles.width, tiles.height), (40, 24));

    let json = serde_json::to_value(&uploaded).unwrap();
    let template = uploaded.object.template().unwrap().signed(HOUR).unwrap();
    let get = |name: &str| server.get(&template.replace("{variant}", name), "");
    let answer = get("zoom.json");
    assert_eq!(answer.status, 200);
    let info: serde_json::Value = serde_json::from_slice(&answer.body).unwrap();
    assert_eq!(info, json["variants"]["zoom"]);
    let own = uploaded.object.tiles_info("zoom").unwrap();
    let own = server.get(&own.signed(HOUR).unwrap(), "");
    assert_eq!((own.status, own.body), (200, answer.body));
    assert_eq!(get("zoom@0_0_0.webp").status, 200);
    assert_eq!(get("zoom@1_0_0.webp").status, 404);
    let tile = uploaded.object.variant("zoom@0_0_0.webp").unwrap();
    assert_eq!(server.get(&tile.signed(HOUR).unwrap(), "").status, 200);
}
