# moxyd_config specification

Turns the text of the config file into the configs of the other crates: checked, with defaults, and with every inherited value filled in.

| In scope | Out of scope |
|---|---|
| YAML, `${VARIABLES}` | Reading the file, command line: `moxyd_cli` |
| Defaults and inheritance, **only here** | Using the settings |
| Checks within and between sections | What needs the network or the disk: constructors and `check` of the other crates |

The meaning of every option is defined in the root [`SPEC.md`](../../SPEC.md), section 2. This document describes how the text becomes a `Config`.

**Principles**

- **Inheritance ends here.** Nobody else asks "is it set in the tenant, or in the bucket, or is there a default?". `Config` has no field that means "inherited".
- **Every crate declares its own config**, next to the code that uses it: `StorageConfig`, `Limits`, `Issuer`, `CoreConfig`, `ProxyConfig`. This crate declares none of them, it only fills them in. Nothing is declared twice.
- **Only `moxyd_cli` depends on this crate.** `moxyd_core` and `moxyd_proxy` do not know that there is a file, YAML or inheritance. So there can be no cycle, and tests of `moxyd_core` build a `CoreConfig` directly.
- Strict: whatever is unknown, has no effect or contradicts itself stops the start. A typo must not store files unencrypted or make them public.
- No I/O. The text and the variables are arguments.

```
moxyd_cli -> moxyd_config -> moxyd_proxy, moxyd_core, moxyd_storage, moxyd_image, moxyd_auth, moxyd_sdk
```

## 1. API

```rust
impl Config {
    /// `var` gives the value of a variable, usually from the environment.
    pub fn parse(text: &str, var: impl Fn(&str) -> Option<String>) -> Result<Self, Error>;

    /// The same without the environment of the installation, for `for_sdk` and
    /// `changes`: variables that `var` does not have get a placeholder.
    pub fn parse_with_placeholders(text: &str, var: impl Fn(&str) -> Option<String>)
        -> Result<(Self, Placeholders), Error>;

    /// What the backend with this issuer needs, without its secret. Only places
    /// for which it has a rule.
    pub fn for_sdk(&self, issuer: &str, key_id: &str) -> Option<moxyd_sdk::Config>;

    /// What changes for a running installation, see section 10. Empty if nothing.
    pub fn changes(&self, new: &Config) -> Vec<Change>;
}
```

In `moxyd_cli`:

```rust
let config = Config::parse(&text, |name| std::env::var(name).ok())?;
let core = Core::new(config.core)?;
let proxy = Proxy::new(core, config.proxy)?;
```

## 2. Result

```rust
pub struct Config {
    pub core: CoreConfig,       // moxyd_core
    pub proxy: ProxyConfig,     // moxyd_proxy
}
```

Besides the error, `Change` and `Placeholders`, this is the only public type of this crate. It hides secrets in `Debug`.

`CoreConfig` is defined in the [spec of `moxyd_core`](../moxyd_core/SPEC.md), section 2, and `ProxyConfig` in the [spec of `moxyd_proxy`](../moxyd_proxy/SPEC.md), section 2. **No field in them means "inherited".**

- One bucket of the file becomes three parts: for `moxyd_storage` (`storage`, `encryption`), for `moxyd_core` and for `moxyd_proxy`. All three always have the same buckets and tenants.
- `outputs` is complete: `"*"` is replaced with the formats that are not listed, in `formats` and in the limits of images, and `quality` is in every `Output`. Nobody else knows that `"*"` exists.

## 3. Inheritance

The first value that is set wins:

| Setting | Order |
|---|---|
| `access` | tenant, bucket, `private` |
| `cdn` | tenant, bucket, `none` |
| `max_age` | tenant, bucket, `1d` |
| `ttl` | tenant, bucket, `never` |
| `images.serve_orig` | tenant, bucket, `false` |
| `cors` | bucket, server, none. The whole list is replaced, never merged |
| `public_url` | bucket, server. There is no default. Replaced as a whole, never merged: a bucket that sets only `base` has `with_moxyd: true` |
| `quality`, for each format on its own | variant, bucket, default of the format |

Everything else belongs to one level and is not inherited. Objects without a tenant use the settings of the bucket.

Example:

```yaml
access: public
ttl: 30d
tenants:
  avatars: {}
  documents: { access: private, ttl: never }
```

| Objects | Visibility | TTL |
|---|---|---|
| without a tenant | public | 30 days |
| `avatars` | public, **inherited** | 30 days, inherited |
| `documents` | private | never |

- `never` and `private` are values like any other, so a tenant can use them to turn off what the bucket sets.
- **`access: public` in a bucket makes every tenant public that does not say otherwise.** `moxyd config check` therefore prints the final access, TTL and `serve_orig` of every tenant, so that this can be seen before the start.

**One default depends on another setting:** `files.unknown` is `allow` without `files.allow`, because then every type is wanted, and `deny` with it. This is safe, because files are always sent as `attachment` with `nosniff`.

New settings follow the same rule: the order is decided and documented here, and the other crates get only the final value.

## 4. From text to `Config`

1. **YAML** into a tree. One document, YAML 1.2: `no` and `on` are text. Repeated keys are an error. Anchors and aliases work, merge keys (`<<`) do not.
2. **No `null`.** An empty value such as `ttl:` is an error, because it looks like a setting and would mean "absent".
3. **Variables** in the values of the tree, not in the text of the file. A secret with `#`, `:` or a line break is then safe and cannot change the structure.
4. **Types.** Unknown fields are an error at every level.
5. **Checks** of section 5.
6. **Inheritance and defaults.** Relies on the checks, so it cannot fail.

Library: `yaml_serde`, the maintained successor of `serde_yaml`, with `serde_path_to_error` for paths in errors.

**Variables**

- `${NAME}`, also inside of a longer text: `https://${HOST}/media`. `NAME` matches `[A-Z_][A-Z0-9_]*`.
- `$${` is a literal `${`. A single `$` has no meaning, so patterns such as `[0-9]+$` need nothing special.
- A variable that is not set **or is empty** is an error. All of them are listed at once.
- Results are text and are not expanded again. A field that is a number or `true` / `false` therefore cannot use a variable; sizes and durations can.
- Not in keys, only in values.

**Sizes and durations** have one parser: `B`, `KiB`, `MiB`, `GiB`; `ms`, `s`, `m`, `h`, `d`. A number without a unit is an error for durations and means bytes for sizes.

**Variants** contain `mode`, `formats` and the settings of `TransformConfig` next to each other. Do not use `#[serde(flatten)]`: a test showed that it accepts unknown fields, so `widht: 128` would silently give a picture of full size. Take `mode` and `formats` out of the map and read the rest as `TransformConfig`.

## 5. Checks

What a constructor checks (`Storage::new`, `Verifier::new`, `ImageProcessor::new`), for example a repeated key id, is not repeated here. The checks below are done only here, because only here the path of a setting is known. `moxyd_core` and `moxyd_proxy` rely on them.

**Names**

- Buckets, tenants and variants are valid names (`moxyd_types::is_name`). `cookie` is a valid cookie name.

**Buckets**

- There is at least one. `files` or `images` is enabled.
- `storage` names a storage that exists. `Storage::new` checks this too, but its message quotes the name, which can be the variable of a secret.
- `max_size` and `max_pixels`, for every format, `ttl`, `file_uploads`, `max_waiting_variants` and all timeouts are above 0. `max_age` may be 0.
- Every bucket has a `public_url`, its own or the one of the server.
- `Urls::new` of `moxyd_auth` accepts all `public_url`. This finds invalid ones and those that overlap.
- `require_tenant` needs at least one tenant.
- `files.allow` is not empty.
- Enabled `images` can be read: there is a variant, or `serve_orig` is on in the bucket or in a tenant.
- `allow_plaintext` needs `encryption: true`.
- `session` needs at least one exact origin.
- Origins are `scheme://host[:port]` without a path, written as browsers send them, and are not repeated. `"*"` is allowed only in a bucket and only alone.

**Tenants**

- `pattern` is a valid regular expression. The type in `moxyd_core` compiles it, always for the whole value: `\A(?:pattern)\z`.
- `images.serve_orig` needs images enabled in the bucket.

**Variants**

- `tiles` is between 128 and 1024, and is not used together with `aspect`, `fit`, `position` or `enlarge`. `moxyd_image` checks it, the path is added here.
- Every source format has at least one output: through its own entry or `"*"`. Source formats are `jpeg`, `png`, `gif`, `webp`, `heic`, `tiff`; outputs are `jpeg`, `png`, `webp`.
- No list is empty or names a format twice.

**Issuers**

- Every rule names a bucket and tenants that exist. Without this check a typo only shows as a 403.

**Not implemented yet**

- Options that a version does not support are an error with exactly these words, never ignored: for example `session: true`, `delete` in `ops` and `max_lifetime.delete`.

`files.allow` and the minimum of `limits.upload_memory` and `limits.source_memory` are checked by `moxyd_core`.

## 6. Errors

```rust
pub struct Error { pub problems: Vec<Problem> }      // never empty
pub struct Problem { pub path: String, pub message: String }
```

```
buckets.family.tenants.users.access: unknown variant `pubic`, expected `private` or `public`
issuers.app.allow[0].bucket: there is no bucket `famly`
```

- Every problem has the path of the setting. Syntax errors of YAML have the line and column instead.
- Steps 2, 3 and 5 report **all** problems, step 4 only the first.
- **No secrets.** `serde` quotes a value of the wrong type, for example a password of digits only. The value is replaced with "invalid value" for `access_key`, `secret_key`, everything in `encryption` and `issuers`, and **every setting with a variable**: a secret can be in the wrong setting.
  - What was expected stays, because it comes from the code: `invalid value, expected a boolean, but a variable is always text`. It is taken only from messages of `serde` that end with it. Other messages can quote the value themselves and are replaced as a whole, with a fixed text for the known ones, such as "the key is not valid base64".
  - Checks do not quote the value of a variable. Names of buckets and tenants in the rules of an issuer that are written directly are shown, otherwise nobody finds the typo.
  - Constructors come later and do not know about variables. `Storage::new` shows the `path` of a folder that does not exist, because the error could not be understood without it.
- **No names of Rust types.** Structs that are read from the file say what they expect with `#[serde(expecting)]`, also in other crates. `raw` replaces the types of numbers.

## 7. Changes in other crates

| Crate | Change | Why |
|---|---|---|
| `moxyd_storage` | `deny_unknown_fields` for `S3Config`, `FsConfig`, `EncryptionConfig`, `EncryptionKey`. Its spec says that rejecting them is up to the loader | A test showed that a loader cannot see them behind `type: s3`. `regoin: eu` is accepted today |
| `moxyd_core`, `moxyd_proxy` | `CoreConfig` and `ProxyConfig`, without `Deserialize` | They are filled in here |
| `moxyd_image` | `Deserialize` for `SourceFormat` and `OutputFormat`, lowercase | `formats` |
| `moxyd_types` | The parser of sizes and durations, with the `serde` feature | `moxyd_image` and `moxyd_auth` have one each, with different units: `1d` is invalid in the first, `500ms` in the second |
| `moxyd_storage` | `StorageConfig` and `BucketConfig` no longer need `Deserialize` | They are filled in here |

## 8. Structure

```
src/
  lib.rs
  error/
  text/        YAML tree, null check, variables
  raw/         what the file looks like: every inherited field is an Option. Private
  resolve/     raw -> CoreConfig and ProxyConfig: inheritance, defaults
  check/       section 5
  changes/     section 10
  placeholders/ values for variables that are not set, and in which text they are
  sdk/         `for_sdk`
```

`raw` types never leave the crate. Only `resolve` decides what an absent field means, `check` looks at what is set.

## 9. Tests

- **Both examples of the root spec** are parsed and compared with a complete expected `CoreConfig` and `ProxyConfig`.
- **Inheritance:** for every row of the table in section 3, each level set alone, all set, and none. A tenant that turns off what the bucket sets.
- **Typos:** an unknown field at every level is an error, found by adding one to every map of the full example. This also covers fields that are added later.
- **`null`** in the place of every value is an error.
- **Variables:** missing, empty, repeated, inside of a text, escaped, with YAML syntax in the value, with `${X}` in the value.
- **Checks:** one broken config for each, with the expected path. Several problems at once are all reported.
- **Secrets:** no value of a secret field in any error or in `Debug`, also with a wrong type or in the wrong setting, and if it looks like an error message.
- **Messages:** the reason stays when the value is hidden, no names of Rust types, the place of a syntax error once.
- **Formats:** `"*"` alone, together with others, missing.
- **Limits of images:** one value, one per format, without `"*"`, 0, an unknown format.
- **Tiles:** too small, too large, together with every setting that is forbidden.

## 10. Comparing two configs

For `moxyd config diff`: what happens to objects, links and access if the new config replaces the old one.

```rust
pub struct Change { pub level: Level, pub effect: Effect, pub path: String, pub message: String }

pub enum Level { Error, Warn }
pub enum Effect { Data, Links, Access, Cost, Check }
```

**Two `Config` are compared, so after inheritance and defaults.** If a bucket becomes `access: public`, there is a change for every tenant that inherits it. A setting that is only written in another way, or in another order, is no change.

- **`Error`:** something that works now stops working for sure, or it cannot be taken back.
- **`Warn`:** it depends on the data or on how moxyd is used, more is possible than before, or it only costs work.

| `Error` | |
|---|---|
| `Data`: objects can no longer be read | A bucket or tenant is gone. A renamed one is a removed and a new one |
| | `parameter` added or removed: the value is part of the path |
| | The storage of a bucket: another `path`, `prefix`, `endpoint` or S3 bucket. Another name for the same place is no change |
| | `files` or `images` turned off |
| | A key of `encryption` removed, or another key under the same id. `encryption` turned on without `allow_plaintext`: the files that are there are not encrypted |
| | `ttl` new or shorter: older objects expire at once, and `gc` deletes them |
| `Links`: URLs, sessions or uploads stop working | `public` to `private`, `serve_orig` turned off, a variant or one of its formats is gone, `public_url`, `cookie` |
| | `tiles` of a variant added, removed or with another size: URLs become 404, or are another part of the image while caches still have the old one |
| | An issuer, one of its keys, a rule or an operation is gone. `any_param` turned off |
| | `require_tenant` turned on. `session` turned off. An origin removed from `cors` |
| `Access`: what was seen once cannot be taken back | `private` to `public`. `serve_orig` turned on in a public place: originals can contain GPS data |

| `Warn` | |
|---|---|
| `Data` | `allow_plaintext` turned off while `encryption` stays: files that are not encrypted cannot be read |
| `Links` | Smaller `max_size` or `max_pixels`, for images compared for each format, fewer types in `allow`, `unknown: deny`: some uploads may now be refused |
| | `width` or `height` of a variant with `tiles`: images that are larger get other levels |
| | Shorter `max_lifetime`: longer ones are 401 at once, also links and cookies that are already out. A warning, because it depends on what the backends use |
| | `cors` with exact origins becomes `*`, which is without credentials: scripts can no longer send the cookie |
| `Access` | `ttl` longer or removed: expired objects can be read again, if `gc` has not deleted them yet |
| | `serve_orig` turned on in a private place, `cdn: revalidate`, `encryption: false` for new files |
| | New issuers, keys, rules or operations, `any_param`, longer `max_lifetime`, new origins in `cors` |
| `Cost` | Settings of a variant, also inherited `quality`: all its images are made again, and the old files stay |
| `Check`: cannot be calculated | `pattern`: some values may no longer match |
| | `listen`: the reverse proxy must change too |
| | Smaller `max_job_memory`: large images can lose a format |
| | The config for `moxyd_sdk` of a backend changes (`for_sdk` of both configs is compared): make it again |

- Everything else, for example other limits, timeouts and credentials of a storage, is not reported: it changes speed and memory, but nothing for users.
- **Rights are compared, not rules:** what an issuer may do in every place, from all of its rules together. Two rules can be written as one.
- **Never a secret.** Keys are compared, but the message says only "another key under the same id".
- Sorted by `level`, `effect` and `path`, errors first.
- Both configs get the defaults of this version. A changed default in a new version of moxyd does not show here, it belongs into the release notes.

Tests: one pair of configs for every entry of the table, in both directions. Equal configs in another order, with other names for the same storage, or with a default written out have no changes. A new setting without an entry here must break a test: every field of `CoreConfig` and `ProxyConfig` is taken apart without `..`.

## 11. Later

- Reloading without a restart.
