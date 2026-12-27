use std::fs;

use crate::support::*;

/// Both files of the root spec, section 2.
fn examples() -> [String; 2] {
    let spec = concat!(env!("CARGO_MANIFEST_DIR"), "/../../SPEC.md");
    let spec = fs::read_to_string(spec).unwrap();
    let mut blocks = spec.split("```yaml\n").skip(1);
    [(); 2].map(|()| {
        let block = blocks.next().unwrap();
        block.split_once("```").unwrap().0.into()
    })
}

#[test]
fn table_of_the_full_example() {
    let mut env = Env::with(&examples()[0]);
    env.set("S3_ENDPOINT", "http://localhost:1");
    env.set("S3_ACCESS_KEY", "a");
    env.set("S3_SECRET_KEY", "s");
    env.set("MOXYD_KEY_1", SECRETS[0].1);
    env.set("BACKEND_SECRET", SECRETS[1].1);

    let output = env.run(&["config", "check"]);
    assert_eq!((output.code, &*output.stderr), (0, ""));
    // The same table is in the spec of this crate.
    let expected = "\
BUCKET     TENANT  ACCESS   TTL    SERVE_ORIG  CDN   MAX_AGE  URL
my-bucket  -       private  never  no          none  1d       https://my-bucket.example.com/moxyd/my-bucket
my-bucket  public  public   never  no          none  1d       https://my-bucket.example.com/moxyd/my-bucket/public
my-bucket  users   private  90d    yes         none  1d       https://my-bucket.example.com/moxyd/my-bucket/users/{user_id}
";
    assert_eq!(output.stdout, expected);
    let spec = concat!(env!("CARGO_MANIFEST_DIR"), "/SPEC.md");
    assert!(fs::read_to_string(spec).unwrap().contains(expected));
}

#[test]
fn connect() {
    let env = Env::new();
    assert_eq!(env.run(&["config", "check", "--connect"]).code, 0);

    let address = format!("127.0.0.1:{}", free_port()).parse().unwrap();
    let env = Env::with(&s3_config(address));
    assert_eq!(env.run(&["config", "check"]).code, 0);
    let err = env.error(1, &["config", "check", "--connect"]);
    assert!(err.contains(r#"storage "main" is not available"#), "{err}");
}

#[test]
fn every_problem_is_printed() {
    let config = CONFIG
        .replace("ttl: 90d", "ttl: 0s")
        .replace("bucket: family", "bucket: famly");
    let env = Env::with(&config);
    for args in [
        &["config", "check"][..],
        &["serve"],
        &["ping"],
        &["token", "read", "family"],
        &["export", "family", "out"],
    ] {
        // Docker reserves 2 for `HEALTHCHECK`.
        let code = if args == ["ping"] { 1 } else { 2 };
        let err = env.error(code, args);
        for path in [
            "\nbuckets.my-bucket.tenants.users.ttl: ",
            "\nissuers.app.allow[0].bucket: ",
            "\nissuers.other.allow[0].bucket: ",
        ] {
            assert!(err.contains(path), "{err}");
        }
    }
    assert!(!env.path("out").exists());

    // Found only by the constructors.
    let config = CONFIG.replace("id: other-1", "id: app-1");
    let env = Env::with(&config);
    let err = env.error(2, &["config", "check"]);
    assert!(err.contains(r#"key id "app-1" is repeated"#), "{err}");

    let mut env = Env::new();
    env.set("APP_SECRET", "visible");
    let err = env.error(2, &["config", "check"]);
    assert!(!err.contains("visible"), "{err}");
}

#[test]
fn which_file() {
    let mut env = Env::new();
    let listen = |name: &str| {
        // Tells which one was read.
        let text = CONFIG.replace("base: https://media", &format!("base: https://{name}"));
        fs::write(env.path(&format!("{name}.yaml")), text).unwrap();
    };
    listen("option");
    listen("variable");
    let read = |env: &Env, args: &[&str]| {
        let output = env.run(&[&["config", "check"], args].concat());
        assert_eq!(output.code, 0, "{}", output.stderr);
        let start = output.stdout.split_once("https://").unwrap().1;
        start.split_once('.').unwrap().0.to_owned()
    };

    assert_eq!(read(&env, &[]), "media");
    env.set("MOXYD_CONFIG", "variable.yaml");
    assert_eq!(read(&env, &[]), "variable");
    assert_eq!(read(&env, &["--config", "option.yaml"]), "option");
    assert_eq!(read(&env, &["-c", "option.yaml"]), "option");

    let err = env.error(2, &["config", "check", "-c", "missing.yaml"]);
    assert!(err.contains("cannot read the config `missing.yaml`"));
}

#[test]
fn arguments() {
    let env = Env::new();
    for args in [
        &[][..],
        &["unknown"],
        &["serve", "--unknown"],
        &["token", "read"],
        &["token", "read", "family", "--lifetime", "1"],
        &["token", "write", "family", "videos"],
        &["token", "write", "family", "files", "--max-size", "1MB"],
    ] {
        let output = env.run(args);
        assert_eq!((output.code, &*output.stdout), (2, ""), "{args:?}");
        assert!(!output.stderr.is_empty(), "{args:?}");
    }
    let version = format!("moxyd {}", env!("CARGO_PKG_VERSION"));
    assert_eq!(env.result(&["--version"]), version);
    assert_eq!(env.run(&["--help"]).code, 0);
}

#[test]
fn generated_keys() {
    // Needs no config.
    let env = Env::new();
    fs::remove_file(env.path("moxyd.yaml")).unwrap();
    let keys = [(); 2].map(|()| env.result(&["key", "generate"]));
    assert_ne!(keys[0], keys[1]);

    let mut env = Env::new();
    env.set("MASTER_KEY", &keys[0]);
    env.set("APP_SECRET", &keys[1]);
    assert_eq!(env.run(&["config", "check"]).code, 0);
}
