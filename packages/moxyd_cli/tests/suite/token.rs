use crate::support::*;

const ID: &str = "01a2a995-da60-7000-8000-000000000001";

#[test]
fn tokens_work() {
    let env = Env::new();
    let server = env.serve();
    let mut origs = Vec::new();
    for area in [
        "family",
        "my-bucket",
        "my-bucket/users/123",
        "my-bucket/public",
    ] {
        let url = env.token(&["write", area, "files", "--url"]);
        assert!(url.starts_with(&format!("{BASE}/moxyd/{area}/files?token=")));
        let answer = server.upload(&url, PDF);
        origs.push(answer["orig"].as_str().unwrap().to_owned());

        let token = env.token(&["write", area, "files", "--max-size", "4B"]);
        let url = format!("/moxyd/{area}/files?token={token}");
        assert_eq!(server.request("POST", &url, "", PDF).status, 413);
        assert_eq!(server.request("POST", &url, "", b"text").status, 201);
    }
    let [family, no_tenant, user, _] = &origs[..] else {
        unreachable!()
    };

    for (areas, allowed, denied) in [
        (&["family"][..], &[family][..], &[no_tenant, user][..]),
        (&["family/*"], &[family], &[no_tenant]),
        (&["my-bucket"], &[no_tenant], &[user]),
        (&["my-bucket/users/123"], &[user], &[no_tenant]),
        (&["my-bucket/users/1"], &[], &[user]),
        (&["my-bucket/users/*"], &[user], &[no_tenant]),
        (&["my-bucket/*"], &[no_tenant, user], &[family]),
        (
            &["family", "my-bucket/users/123"],
            &[family, user],
            &[no_tenant],
        ),
    ] {
        let token = env.token(&[&["read"], areas].concat());
        let cookie = format!("Cookie: moxyd_token={token}\r\n");
        for (urls, status) in [(allowed, 200), (denied, 403)] {
            for url in urls {
                assert_eq!(server.get(url, &cookie).status, status, "{areas:?} {url}");
            }
        }
    }

    for url in &origs {
        let signed = env.token(&["url", url, "--lifetime", "1h"]);
        assert_eq!(server.get(&signed, "").body, PDF);
    }

    // A template covers every variant.
    let url = env.token(&["write", "family", "images", "--url"]);
    let photo = include_bytes!("../../../moxyd_image/tests/fixtures/progressive.jpg");
    let answer = server.upload(&url, photo);
    let signed = env.token(&["url", answer["url_template"].as_str().unwrap()]);
    for (name, status) in [("preview", 200), ("preview.jpeg", 200), ("_orig", 401)] {
        let url = signed.replace("{variant}", name);
        assert_eq!(server.get(&url, "").status, status, "{name}");
    }
}

#[test]
fn tokens_for_one_upload() {
    let env = Env::new();
    let server = env.serve();
    let url = env.token(&["write", "family", "files", "--url"]);
    let first = server.upload(&url, PDF);
    // Also if the body is another one. It is not stored.
    let again = server.request("POST", &url, "", b"other");
    assert_eq!(again.status, 200);
    let again: serde_json::Value = serde_json::from_slice(&again.body).unwrap();
    assert_eq!(again, first);

    // The first upload did not finish.
    let url = env.token(&["write", "family", "files", "--url"]);
    let (signed, _) = url
        .split_once("token=")
        .unwrap()
        .1
        .rsplit_once('.')
        .unwrap();
    let day = signed.split('.').nth(3).unwrap().parse::<u64>().unwrap() / 86_400;
    let used = env.path("storage/moxyd_used");
    assert_eq!(files(&used).len(), 1);
    server.upload(&url, PDF);
    let (name, _) = files(&used)
        .into_iter()
        .find(|(_, id)| id != first["id"].as_str().unwrap().as_bytes())
        .unwrap();
    assert!(name.starts_with(&format!("{day}/")), "{name}");
    std::fs::write(used.join(name), "").unwrap();
    let answer = server.request("POST", &url, "", PDF);
    assert_eq!(answer.status, 409);
    let answer = String::from_utf8(answer.body).unwrap();
    assert!(answer.contains("\"already_used\""), "{answer}");

    let url = env.token(&["write", "family", "files", "--many", "--url"]);
    let ids = [(); 2].map(|()| server.upload(&url, PDF)["id"].clone());
    assert_ne!(ids[0], ids[1]);
}

#[test]
fn mistakes() {
    let env = Env::new();
    let object = |area: &str| format!("{BASE}/moxyd/{area}/files/{ID}/_orig");
    let (family, value) = (object("family"), object("my-bucket/users/x"));
    let images = format!("{BASE}/moxyd/my-bucket/images/{ID}/small");
    let foreign = family.replace("media", "other");
    let photo = |name: &str| format!("{BASE}/moxyd/family/images/{ID}/{name}");
    let (unknown, webp) = (photo("nosuch"), photo("preview.webp"));

    for (args, expected) in [
        (&["read", "family", "--key", "none"][..], "no key `none`"),
        (
            &["read", "family", "--lifetime", "25h"],
            "the limit is 86400 s",
        ),
        (
            &["read", "family", "--lifetime", "10ms"],
            "below one second",
        ),
        (&["read", "famly"], "no bucket `famly`"),
        (&["read", "family/users"], "no tenant `users`"),
        (
            &["read", "my-bucket/users"],
            "needs a value: `my-bucket/users/<user_id>`",
        ),
        (
            &["read", "my-bucket/users/x"],
            "`x` is not a valid `user_id`",
        ),
        (&["read", "my-bucket/public/1"], "has no values"),
        (
            &["read", "family", "--key", "other-1"],
            "do not allow `read` for `family`",
        ),
        (&["read", "family/*", "--key", "other-1"], "`any_param`"),
        (
            &["write", "family", "files", "--lifetime", "2h"],
            "the limit is 3600 s",
        ),
        (&["write", "family/*", "files"], "`*` is only for reading"),
        (
            &["write", "my-bucket/users/*", "files"],
            "`*` is only for reading",
        ),
        (
            &["write", "my-bucket", "images"],
            "`images` are not enabled",
        ),
        (
            &["write", "my-bucket", "files", "--key", "other-1"],
            "do not allow `write` for",
        ),
        (
            &["write", "family", "files", "--max-size", "0"],
            "`max_size` is 0",
        ),
        (
            &["url", &family, "--lifetime", "7d"],
            "rounded up by one hour",
        ),
        (
            &["url", &family, "--key", "other-1"],
            "do not allow `read_url` for",
        ),
        (
            &["write", "family", "files", "--many", "--key", "other-1"],
            "do not allow `write_many` for",
        ),
        (&["url", &value], "`x` is not a valid `user_id`"),
        (&["url", &images], "`images` are not enabled"),
        (&["url", &unknown], "no variant `nosuch`"),
        (&["url", &webp], "no variant `preview.webp`"),
        (&["url", &foreign], "not a URL of a moxyd object"),
        (&["url", "/moxyd/family"], "not a URL of a moxyd object"),
    ] {
        let mut args = [&["token"], args].concat();
        if !args.contains(&"--key") {
            args.extend(["--key", "app-1"]);
        }
        let err = env.error(2, &args);
        assert!(err.contains(expected), "{args:?}: {err}");
    }

    let env = Env::with(&CONFIG.replace("serve_orig: true", "serve_orig: false"));
    let err = env.error(2, &["token", "url", &photo("_orig"), "--key", "app-1"]);
    assert!(err.contains("`serve_orig`"), "{err}");

    let config = CONFIG.replace(
        "    files: { enabled: true, unknown: allow }\n    tenants:",
        "    files: { enabled: true }\n    require_tenant: true\n    tenants:",
    );
    let env = Env::with(&config);
    let err = env.error(
        2,
        &["token", "write", "my-bucket", "files", "--key", "app-1"],
    );
    assert!(err.contains("need a tenant"), "{err}");
}

#[test]
fn several_keys() {
    let env = Env::new();
    let err = env.error(2, &["token", "read", "family"]);
    assert!(
        err.contains("choose one with `--key`: `app-1`, `other-1`"),
        "{err}"
    );

    let start = CONFIG.find("  other:\n").unwrap();
    let end = CONFIG.find("buckets:\n  family:").unwrap();
    let env = Env::with(&[&CONFIG[..start], &CONFIG[end..]].concat());
    assert!(
        env.result(&["token", "read", "family"])
            .starts_with("v1.app-1.")
    );
}
