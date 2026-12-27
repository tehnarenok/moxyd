//! `config diff`.

use std::{fs, io::Write, process::Stdio};

use crate::support::*;

#[test]
fn output_and_exit_codes() {
    let mut env = Env::new();
    let write = |name: &str, text: &str| fs::write(env.path(name), text).unwrap();
    let warning = CONFIG.replace("ttl: 90d", "ttl: 91d");
    let both = CONFIG
        .replace("ttl: 90d", "ttl: 30d")
        .replace("width: 64,", "width: 65,");
    write("warning.yaml", &warning);
    write("both.yaml", &both);
    write("invalid.yaml", &CONFIG.replace("ttl: 90d", "ttl: 0s"));
    env.unset_all();

    let diff = |old: &str, new: &str, more: &[&str]| {
        let args = [&["config", "diff", old, new, "--no-env"], more].concat();
        env.run(&args)
    };
    for (new, level, code) in [
        ("moxyd.yaml", "error", 0),
        ("moxyd.yaml", "warn", 0),
        ("moxyd.yaml", "never", 0),
        ("warning.yaml", "error", 0),
        ("warning.yaml", "warn", 1),
        ("warning.yaml", "never", 0),
        ("both.yaml", "error", 1),
        ("both.yaml", "warn", 1),
        ("both.yaml", "never", 0),
    ] {
        let output = diff("moxyd.yaml", new, &["--fail-on", level]);
        assert_eq!(output.code, code, "{new} {level}");
    }

    let output = diff("moxyd.yaml", "both.yaml", &[]);
    assert_eq!(output.code, 1);
    assert_eq!(output.stderr, "1 error, 1 warning\n");
    let expected = "\
error  data    buckets.my-bucket.tenants.users.ttl     90d -> 30d, older objects expire at once
warn   cost    buckets.family.images.variants.preview  all its images are made again
";
    assert_eq!(output.stdout, expected);

    let output = diff("moxyd.yaml", "moxyd.yaml", &[]);
    assert_eq!(
        (&*output.stdout, &*output.stderr),
        ("", "0 errors, 0 warnings\n")
    );

    for (old, new, expected) in [
        ("moxyd.yaml", "invalid.yaml", "`invalid.yaml` is not valid"),
        ("invalid.yaml", "moxyd.yaml", "`invalid.yaml` is not valid"),
        (
            "missing.yaml",
            "moxyd.yaml",
            "cannot read the config `missing.yaml`",
        ),
        ("-", "-", "only one"),
    ] {
        let err = env.error(2, &["config", "diff", old, new, "--no-env"]);
        assert!(err.contains(expected), "{err}");
    }
    let err = env.error(2, &["config", "diff", "moxyd.yaml", "both.yaml"]);
    assert!(err.contains("`MASTER_KEY` is not set"), "{err}");
}

#[test]
fn stdin() {
    let env = Env::new();
    for (args, expected) in [
        (["-", "moxyd.yaml"], "30d -> 90d"),
        (["moxyd.yaml", "-"], "90d -> 30d"),
    ] {
        let mut child = env
            .command(&[&["config", "diff"], &args[..]].concat())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let text = CONFIG.replace("ttl: 90d", "ttl: 30d");
        let mut stdin = child.stdin.take().unwrap();
        stdin.write_all(text.as_bytes()).unwrap();
        drop(stdin);
        let output = child.wait_with_output().unwrap();
        let output = String::from_utf8(output.stdout).unwrap();
        assert!(output.contains(expected), "{output}");
    }
}

#[test]
fn no_secret_is_printed() {
    let env = Env::new();
    let [(_, master), (_, app), (_, other)] = SECRETS;
    let old = CONFIG
        .replace("${MASTER_KEY}", master)
        .replace("${APP_SECRET}", app);
    let new = CONFIG
        .replace("${MASTER_KEY}", app)
        .replace("${APP_SECRET}", master);
    fs::write(env.path("old.yaml"), old).unwrap();
    fs::write(env.path("new.yaml"), new).unwrap();
    let output = env.run(&["config", "diff", "old.yaml", "new.yaml"]);
    assert_eq!(output.stdout.lines().count(), 2, "{}", output.stdout);
    for secret in [master, app, other] {
        assert!(!output.stdout.contains(secret) && !output.stderr.contains(secret));
    }
}
