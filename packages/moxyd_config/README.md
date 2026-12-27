# moxyd_config

Turns `moxyd.yaml` into the configs of the other crates: checked, with defaults, and with everything filled in that a tenant inherits from its bucket.

- **All mistakes at once,** each with its place in the file. An unknown setting is a mistake too, so a typo cannot turn off encryption without a word.
- `${NAME}` is a variable from the environment. Its value never appears in an error.
- It also compares two configs (`Config::changes`), and makes the one of a backend (`Config::for_sdk`).

```rust
use moxyd_config::Config;

let text = r#"
server: { public_url: { base: "https://media.example.com" } }
storages: { main: { type: fs, path: /data } }
buckets:
  blog: { storage: main, access: publik, files: { enabled: true } }
"#;
let err = Config::parse(text, |name| std::env::var(name).ok()).unwrap_err();
assert!(err.to_string().starts_with("buckets.blog.access: "));
```

It reads no files. That and the commands are in [`moxyd_cli`](../moxyd_cli/).

More: [specification](SPEC.md), and [what every option means](../../SPEC.md#2-config).
