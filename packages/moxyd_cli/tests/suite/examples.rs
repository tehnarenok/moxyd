//! The configs in `/examples` work, each with an upload.

use std::{collections::BTreeSet, fs, path::PathBuf};

use crate::support::*;

const PHOTO: &[u8] = include_bytes!("../../../moxyd_image/tests/fixtures/progressive.jpg");

fn folder() -> PathBuf {
    concat!(env!("CARGO_MANIFEST_DIR"), "/../../examples").into()
}

/// Every `${NAME}` gets a key of its own.
fn env(example: &str) -> Env {
    let config = fs::read_to_string(folder().join(example).join("moxyd.yaml")).unwrap();
    // Several tests run at the same time.
    let listen = "listen: 127.0.0.1:8080";
    assert_eq!(config.matches(listen).count(), 1, "{example}");
    let mut env = Env::with(&config.replace(listen, "listen: 127.0.0.1:0"));
    fs::create_dir(env.path("data")).unwrap();

    let without_comments = config.lines().filter_map(|line| line.split('#').next());
    let names: BTreeSet<_> = without_comments
        .flat_map(|line| line.split("${").skip(1))
        .map(|rest| rest.split_once('}').unwrap().0.to_owned())
        .collect();
    for name in names {
        let key = env.result(&["key", "generate"]);
        env.set(&name, &key);
    }
    env
}

/// `area` can be read by everybody, or only with a signature.
fn check(example: &str, area: &str, variants: [&str; 2], is_public: bool) {
    let env = env(example);
    let server = env.serve();
    let url = env.result(&["token", "write", area, "images", "--url"]);
    let uploaded = server.upload(&url, PHOTO);
    let template = uploaded["url_template"].as_str().unwrap();
    let url = match is_public {
        true => template.to_owned(),
        false => env.result(&["token", "url", template]),
    };
    let expected = if is_public { 200 } else { 401 };
    for variant in variants {
        let get = |url: &str| server.get(&url.replace("{variant}", variant), "").status;
        assert_eq!(get(&url), 200, "{example} {variant}");
        assert_eq!(get(template), expected, "{example} {variant}");
    }
}

#[test]
fn family_archive() {
    check("family-archive", "family", ["preview", "screen"], false);
}

#[test]
fn public_images() {
    check("public-images", "blog", ["small", "large"], true);
}

#[test]
fn users() {
    check("users", "app/avatars/1", ["small", "large"], true);
    check("users", "app/documents/1", ["small", "large"], false);

    // The file for the SDK belongs to the config.
    let mut env = env("users");
    env.unset_all();
    let sdk = env.run(&["config", "sdk", "backend", "--no-env"]);
    let file = fs::read_to_string(folder().join("users/moxyd-sdk.json")).unwrap();
    // If not: `moxyd config sdk backend --no-env > moxyd-sdk.json` in its folder.
    assert_eq!(file, sdk.stdout);
}

/// None is forgotten here or in the list.
#[test]
fn list() {
    let folders = fs::read_dir(folder()).unwrap().map(|entry| entry.unwrap());
    let folders = folders.filter(|entry| entry.path().is_dir());
    let mut names: Vec<_> = folders
        .map(|entry| entry.file_name().into_string().unwrap())
        .collect();
    names.sort();
    let expected = ["family-archive", "public-images", "reverse-proxy", "users"];
    assert_eq!(names, expected);
    let list = fs::read_to_string(folder().join("README.md")).unwrap();
    for name in names {
        assert!(folder().join(&name).join("README.md").exists(), "{name}");
        assert!(list.contains(&format!("({name}/)")), "{name}");
    }
}
