use std::{
    fs,
    io::{Write, stderr},
    os::unix::fs::PermissionsExt,
    path::Path,
};

use crate::support::*;

/// Uploads, and returns the id.
fn upload(env: &Env, server: &Server, area: &str, media: &str, content: &[u8]) -> String {
    let url = env.token(&["write", area, media, "--url"]);
    let id = &server.upload(&url, content)["id"];
    id.as_str().unwrap().into()
}

fn summary(exported: u32, skipped: u32, failed: u32) -> String {
    format!("exported {exported}, skipped {skipped} that were already there, failed {failed}\n")
}

#[test]
fn same_files_as_uploaded() {
    let env = Env::new();
    let server = env.serve();
    let photo = include_bytes!("../../../moxyd_image/tests/fixtures/small.heic");
    let large: Vec<u8> = (0..300_000_u32).map(|i| (i % 251) as u8).collect();

    let photo_id = upload(&env, &server, "family", "images", photo);
    let pdf = upload(&env, &server, "family", "files", PDF);
    let large_id = upload(&env, &server, "family", "files", &large);
    let no_tenant = upload(&env, &server, "my-bucket", "files", PDF);
    let user = upload(&env, &server, "my-bucket/users/123", "files", &large);
    let other = upload(&env, &server, "my-bucket/users/4", "files", b"");
    let public = upload(&env, &server, "my-bucket/public", "files", PDF);
    // Needs no running moxyd.
    drop(server);

    let export = |args: &[&str], expected: Vec<(String, &[u8])>| {
        let count = u32::try_from(expected.len()).unwrap();
        let mut expected: Vec<_> = expected
            .into_iter()
            .map(|(name, content)| (name, content.to_vec()))
            .collect();
        expected.sort();
        for summary in [summary(count, 0, 0), summary(0, count, 0)] {
            let output = env.run(&[&["export"], args].concat());
            assert_eq!((output.code, &*output.stdout), (0, ""), "{}", output.stderr);
            assert!(output.stderr.contains("not encrypted"));
            assert!(output.stderr.ends_with(&summary), "{}", output.stderr);
            assert!(files(&env.path(args[1])) == expected, "{args:?}");
        }
    };
    export(
        &["family", "family/out"],
        vec![
            (format!("images/{photo_id}.heic"), photo),
            (format!("files/{pdf}.pdf"), PDF),
            (format!("files/{large_id}"), &large),
        ],
    );
    let user = (format!("users/123/files/{user}"), &*large);
    let other = (format!("users/4/files/{other}"), &b""[..]);
    let public = (format!("public/files/{public}.pdf"), PDF);
    export(
        &["my-bucket", "all"],
        vec![
            (format!("files/{no_tenant}.pdf"), PDF),
            user.clone(),
            other.clone(),
            public.clone(),
        ],
    );
    let users = vec![user.clone(), other];
    export(&["my-bucket", "users", "--tenant", "users"], users);
    export(&["my-bucket", "user", "--tenant", "users/123"], vec![user]);
    export(&["my-bucket", "public", "--tenant", "public"], vec![public]);
}

fn mode(path: &Path) -> u32 {
    fs::metadata(path).unwrap().permissions().mode() & 0o777
}

fn set_mode(path: &Path, mode: u32) {
    fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
}

#[test]
fn only_for_the_user() {
    let env = Env::new();
    let server = env.serve();
    let id = upload(&env, &server, "my-bucket/users/1", "files", PDF);
    drop(server);

    // The folder that is already there belongs to the user, moxyd leaves it.
    let out = env.path("out");
    fs::create_dir(&out).unwrap();
    set_mode(&out, 0o755);
    let folder = out.join("users/1/files");
    let file = folder.join(format!("{id}.pdf"));
    for left_behind in [false, true] {
        if left_behind {
            let part = folder.join(format!("{id}.pdf.part"));
            fs::rename(&file, &part).unwrap();
            set_mode(&part, 0o644);
        }
        assert_eq!(env.run(&["export", "my-bucket", "out"]).code, 0);
        assert_eq!(mode(&file), 0o600);
    }
    assert_eq!(mode(&out), 0o755);
    for new in ["users", "users/1", "users/1/files"] {
        assert_eq!(mode(&out.join(new)), 0o700, "{new}");
    }
}

/// Only what is in there is missing.
#[test]
fn unreadable_folder() {
    let env = Env::new();
    let server = env.serve();
    for area in ["my-bucket", "my-bucket/users/1", "my-bucket/public"] {
        upload(&env, &server, area, "files", PDF);
    }
    drop(server);

    let locked = env.path("storage/moxyd_data/my-bucket/users");
    set_mode(&locked, 0);
    // root can read everything.
    let is_root = fs::read_dir(&locked).is_ok();
    let output = env.run(&["export", "my-bucket", "out"]);
    set_mode(&locked, 0o755);
    if is_root {
        // Unlike `eprintln`, this is also shown if the test passes.
        let _ = writeln!(
            stderr(),
            "unreadable_folder: SKIPPED, root reads everything"
        );
        return;
    }
    let err = &output.stderr;
    assert_eq!(output.code, 1, "{err}");
    assert!(err.contains("cannot list some objects: "), "{err}");
    assert!(err.contains("my-bucket/users"), "{err}");
    assert!(err.contains(&summary(2, 0, 0)), "{err}");
    assert!(err.contains("could not be listed completely"), "{err}");
    // It goes to a pipe here.
    assert!(!err.contains('\x1b'), "{err}");
    assert_eq!(files(&env.path("out")).len(), 2);
}

/// The folder of a tenant and the file of an object without one have the same path.
#[test]
fn taken_path() {
    let config = CONFIG
        .replace(
            "tenants: [users, public]",
            "tenants: [users, public, files]",
        )
        .replace(
            "      public: { access: public }",
            "      public: { access: public }
      files: { parameter: { name: any, pattern: \".*\" } }",
        );
    let env = Env::with(&config);
    let server = env.serve();
    let plain = upload(&env, &server, "my-bucket", "files", PDF);
    let name = format!("{plain}.pdf");
    let area = format!("my-bucket/files/{name}");
    let tenant = upload(&env, &server, &area, "files", PDF);
    for area in ["my-bucket", "my-bucket/users/1", "my-bucket/public"] {
        upload(&env, &server, area, "files", PDF);
    }
    drop(server);

    // Whichever of the two is there first stays.
    let args = ["export", "my-bucket", "folder", "--tenant", "files"];
    assert_eq!(env.run(&args).code, 0);
    fs::create_dir_all(env.path("file/files")).unwrap();
    fs::write(env.path("file/files").join(&name), PDF).unwrap();

    for (dir, failed) in [("folder", &plain), ("file", &tenant)] {
        let output = env.run(&["export", "my-bucket", dir]);
        let err = &output.stderr;
        assert_eq!(output.code, 1, "{err}");
        assert!(err.contains(&format!("failed: {failed}: ")), "{err}");
        assert!(err.contains("is taken"), "{err}");
        assert!(err.contains(&summary(3, 1, 1)), "{err}");
        let files = files(&env.path(dir));
        assert_eq!(files.len(), 4, "{files:?}");
        assert!(files.iter().all(|(_, content)| content == PDF));
    }
}

#[test]
fn damaged_and_interrupted() {
    let env = Env::new();
    let server = env.serve();
    let large = vec![b'x'; 200_000];
    let ids: Vec<String> = (0..12)
        .map(|_| upload(&env, &server, "family", "files", &large))
        .collect();
    let plain = upload(&env, &server, "my-bucket", "files", &large);
    drop(server);

    let stored = |id: &str| {
        let storage = env.path("storage");
        let files = files(&storage).into_iter().map(|(name, _)| name);
        let mut orig = files.filter(|name| name.contains(id) && name.ends_with("/_orig"));
        storage.join(orig.next_back().unwrap())
    };
    let flip = |id: &str| {
        let mut content = fs::read(stored(id)).unwrap();
        // Not in the first chunk, so it is noticed late.
        content[150_000] ^= 1;
        fs::write(stored(id), content).unwrap();
    };
    flip(&ids[3]);
    fs::remove_file(stored(&ids[5])).unwrap();

    let output = env.run(&["export", "family", "out"]);
    assert_eq!((output.code, &*output.stdout), (1, ""));
    assert!(
        output.stderr.contains(&summary(10, 0, 2)),
        "{}",
        output.stderr
    );
    for id in [&ids[3], &ids[5]] {
        assert!(output.stderr.contains(&format!("failed: {id}: ")));
    }
    let folder = env.path("out/files");
    let exported = files(&folder);
    assert_eq!(exported.len(), 10);
    assert!(exported.iter().all(|(_, content)| *content == large));

    // What an interrupted export can leave behind.
    flip(&ids[3]);
    fs::write(folder.join(&ids[0]), "short").unwrap();
    fs::remove_file(folder.join(&ids[1])).unwrap();
    fs::write(folder.join(format!("{}.part", ids[1])), vec![0; 300_000]).unwrap();
    let output = env.run(&["export", "family", "out"]);
    assert!(
        output.stderr.contains(&summary(3, 8, 1)),
        "{}",
        output.stderr
    );
    let exported = files(&folder);
    assert_eq!(exported.len(), 11);
    assert!(exported.iter().all(|(_, content)| *content == large));

    // Without encryption, only the hash tells.
    flip(&plain);
    let output = env.run(&["export", "my-bucket", "plain"]);
    assert!(
        output.stderr.contains(&summary(0, 0, 1)),
        "{}",
        output.stderr
    );
    assert_eq!(files(&env.path("plain")).len(), 0);
}

#[test]
fn mistakes() {
    let env = Env::new();
    for (args, expected) in [
        (&["famly", "out"][..], "no bucket `famly`"),
        (
            &["my-bucket", "out", "--tenant", "user"],
            "no tenant `user`",
        ),
        (
            &["my-bucket", "out", "--tenant", "users/x"],
            "not a valid `user_id`",
        ),
        (
            &["my-bucket", "out", "--tenant", "public/1"],
            "has no values",
        ),
    ] {
        let err = env.error(2, &[&["export"], args].concat());
        assert!(err.contains(expected), "{err}");
    }
    assert!(!env.path("out").exists());

    // A file where the folder should be.
    let server = env.serve();
    upload(&env, &server, "family", "files", PDF);
    let err = env.error(1, &["export", "family", "moxyd.yaml"]);
    assert!(err.contains("cannot write `moxyd.yaml/"), "{err}");
}
