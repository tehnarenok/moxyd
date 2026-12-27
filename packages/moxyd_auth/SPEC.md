# moxyd_auth specification

Status: draft, 2026-12-26

Issues and verifies tokens and signed URLs. It is used from both sides:

- **backends** issue access without any request to moxyd. They use it through `moxyd_sdk` (section 6);
- **the proxy** verifies it.

| In scope | Out of scope |
|---|---|
| Key derivation, signing, verification | HTTP: cookies, headers, status codes |
| Token contents, signed URL parameters | Which tenants and buckets exist, `public` / `private` |
| Lifetime checks, checking and building object URLs | What backends call: `moxyd_sdk`, section 6 |
| Issuer `allow` rules | TTL, `serve_orig` |

The wire format is defined in the root [`SPEC.md`](../../SPEC.md), section 6. SDKs in other languages follow it too. This document describes the crate.

**Principles**

- No dependency on other moxyd crates except `moxyd_types`: backends must not pull in S3 or image codecs.
- No I/O and no async. The current time is always an argument, so everything can be tested.
- The JSON inside of tokens is internal. The API uses its own types, in which a missing field cannot be mistaken for a permission.
- `ObjectId`, `Tenant`, `MediaType` and the rules for names come from `moxyd_types`, which `moxyd_storage` uses too. The types are re-exported.

## 1. Access types

```rust
/// What a request wants to touch. Built by the proxy from the URL.
pub struct Target<'a> {
    pub bucket: &'a str,
    pub tenant: Option<TargetTenant<'a>>,   // None: object without a tenant
}

pub struct TargetTenant<'a> {
    pub name: &'a str,
    pub value: Option<&'a str>,             // None: tenant without a parameter
}

/// Read access.
pub struct Grant {
    pub bucket: String,
    pub scope: Scope,
}

pub enum Scope {
    NoTenant,
    Tenant { name: String, param: Param },
    Any,
}

pub enum Param {
    None,                                   // tenant without a parameter
    Exact(String),
    Any,
}
```

**When a scope covers a target** in the same bucket:

| Scope | No tenant | `public` | `users/123` |
|---|---|---|---|
| `NoTenant` | yes | no | no |
| `Tenant public, None` | no | yes | no |
| `Tenant public, Any` | no | yes | no |
| `Tenant users, None` | no | no | **no** |
| `Tenant users, Exact("123")` | no | no | yes |
| `Tenant users, Any` | no | no | yes |
| `Any` | yes | yes | yes |

`None` matches only a target without a value. A forgotten user id therefore gives no access instead of access to everyone. `Any` covers the whole tenant, with or without a parameter. This crate does not know which tenants have a parameter and does not need to.

**One token, one action.** Read, write and delete are separate kinds of tokens. A read token lies in a cookie, so it must not be able to change anything. Listing cannot be granted at all, it is only a command of moxyd.

**Tokens never name a single object.** The narrowest grant is one tenant value, for example one user. There is deliberately no field for an object id, neither in these types nor in the token. Access to one object is given only with a signed URL.

## 2. Keys

```rust
pub struct Secret(/* 32 bytes */);

impl Secret {
    pub fn generate() -> Result<Self>;
    pub fn from_base64(text: &str) -> Result<Self>;
    pub fn to_base64(&self) -> Zeroizing<String>;
    /// Key for one day and one purpose, to hand to a less trusted service.
    pub fn derive(&self, day: UnixDay, purpose: Purpose) -> DerivedKey;
}

pub enum Purpose { Token, Url }

/// `DerivedKey` also has `to_base64` and `from_base64(text, day, purpose)`.

/// Days since 1970-01-01 in UTC: unix seconds / 86400. Not a day of the month,
/// so the keys never repeat.
pub struct UnixDay(u32);

impl UnixDay {
    pub fn at(time: SystemTime) -> Option<Self>;   // None: out of range
    pub fn from_number(number: u32) -> Self;
    pub fn number(self) -> u32;
}
```

- Secrets and derived keys are wiped on drop and hidden in `Debug`.
- A key id matches `[a-z0-9_-]{1,64}`. An invalid id is not quoted in errors, because it could be a secret in the wrong field.

## 3. Issuing

```rust
impl Signer {
    pub fn new(key_id: &str, secret: Secret) -> Result<Self>;
    pub fn from_derived(key_id: &str, key: DerivedKey) -> Result<Self>;

    pub fn read_token(&self, grants: &[Grant], lifetime: Duration, now: SystemTime) -> Result<String>;
    pub fn write_token(&self, upload: &Upload, lifetime: Duration, now: SystemTime) -> Result<String>;
    pub fn delete_token(&self, area: &Deletion, lifetime: Duration, now: SystemTime) -> Result<String>;
    /// Read access to one URL, or to all variants if it is a template.
    /// Returns the URL with query parameters.
    pub fn sign_url(&self, url: &ObjectUrl, lifetime: Duration, now: SystemTime) -> Result<String>;
}

pub struct Upload {
    pub bucket: String,
    pub scope: Scope,             // Scope::Any and Param::Any are rejected
    pub media: MediaType,         // Files | Images
    pub max_size: Option<u64>,
}

pub struct Deletion {
    pub bucket: String,
    pub scope: Scope,             // Scope::Any and Param::Any are rejected
}
```

Example:

```rust
let signer = Signer::new("backend-1", Secret::from_base64(&env)?)?;

let cookie = signer.read_token(
    &[Grant {
        bucket: "my-bucket".into(),
        scope: Scope::Tenant { name: "users".into(), param: Param::Exact("123".into()) },
    }],
    Duration::from_secs(3600),
    SystemTime::now(),
)?;
```

- `sign_url` signs `/<bucket>` and what follows. Everything before the bucket is not signed.
- Mistakes fail here, not later in the proxy: an empty list of grants, an invalid name or value, a lifetime of 0.
- `Signer` does not know the maximum lifetimes. They exist in one place, `max_lifetime` in the moxyd config, and only the proxy checks them. What is too long is rejected there with `InvalidLifetime`; the log names the issuer, the lifetime and the limit.
- A read token must fit into a cookie. More than 3800 characters returns `TooLarge`. A normal user needs one or two grants. If the tenant values are UUIDs, 45 grants fit.
- A signer made from a derived key works only for its own day and purpose, otherwise `WrongKey`.

**Signed URLs repeat.** This applies only to them, and they only give read access. Tokens, including the write token in an upload URL, always get the exact time.

`iat` is rounded down to a step, one hour by default, and `exp = iat + step + lifetime`, so that browsers can cache the image. The step is set with `with_url_step`; it must divide 24 hours, so that rounding never moves `iat` to another day. The step counts towards the maximum lifetime: with `url: 7d`, a URL can be signed for 7 days minus one step.

## 4. URLs

Checking and building URLs. This is the part under `moxyd_sdk` (section 6), backends do not call it directly. It needs no secret and no network.

```rust
/// First segment of every path of objects in moxyd. The proxy uses it too.
pub const ROOT: &str = "moxyd";

/// `<base>/moxyd/<bucket>/…`, or without `/moxyd`.
pub struct PublicUrl {
    pub base: String,             // a full http(s) URL, can have a path
    pub with_moxyd: bool,         // default: true
}

/// Buckets and their `public_url`, the same values as in the moxyd config.
pub struct Urls;

impl Urls {
    pub fn new(buckets: &[(&str, &PublicUrl)]) -> Result<Self>;
    /// Accepts a template or a URL of one object. `NotMoxyd` if it is anything else.
    pub fn parse(&self, url: &str) -> Result<ObjectUrl>;
    /// Builds the URL from an id, without asking anyone.
    pub fn build(&self, object: &ObjectId, name: UrlName) -> Result<ObjectUrl>;
    /// Where to send an upload. Without a token.
    pub fn build_upload(&self, path: &UploadPath) -> Result<String>;
    /// The URL of an object without a name, to check that it exists.
    pub fn build_unnamed(&self, object: &ObjectId) -> Result<String>;
}

pub struct ObjectId {
    pub bucket: String,
    pub tenant: Option<Tenant>,   // name and optional value
    pub media: MediaType,
    pub id: Uuid,
}

pub enum UrlName {
    Template,                     // `{variant}`
    Variant(String),              // `small` or `small.webp`
    Orig,
}

/// `/<bucket>/<scope>/<type>/<id>/<name>`, the part that belongs to moxyd.
/// The proxy parses requests into it, after removing `/moxyd`.
pub struct ObjectPath {
    pub object: ObjectId,
    pub name: UrlName,
}

impl ObjectPath {
    /// Fails for a template: a request always has a real name.
    pub fn parse(path: &str) -> Result<Self>;
    /// `/<bucket>/<scope>/<type>/<id>`, an object without a name.
    pub fn parse_unnamed(path: &str) -> Result<ObjectId>;
    pub fn target(&self) -> Target<'_>;     // for tokens
}

/// `/<bucket>/<scope>/<type>`, where uploads go. Has `parse` and `target` too.
pub struct UploadPath {
    pub bucket: String,
    pub tenant: Option<Tenant>,
    pub media: MediaType,
}

/// An `ObjectPath` or a template with its `public_url`.
impl ObjectUrl {
    pub fn object(&self) -> &ObjectId;
    pub fn name(&self) -> &UrlName;
    pub fn as_str(&self) -> &str;
    /// Every field that is set must match, otherwise `Mismatch`.
    pub fn expect(&self, expected: &Expected) -> Result<()>;
}

#[derive(Default)]
pub struct Expected<'a> {
    pub bucket: Option<&'a str>,
    pub scope: Option<&'a Scope>, // tenant and its value
    pub media: Option<MediaType>,
    pub template: Option<bool>,
}
```

What the SDK does with the template of a new avatar that a browser sends:

```rust
let url = urls.parse(&input)?;                       // it belongs to moxyd
url.expect(&Expected {
    bucket: Some("my-bucket"),
    scope: Some(&Scope::Tenant { name: "users".into(), param: Param::Exact(user_id) }),
    media: Some(MediaType::Images),
    template: Some(true),
})?;                                                 // and to this user
```

- This crate adds everything after `base`, and nobody else applies `with_moxyd`. Several buckets can have the same `PublicUrl`, usually all do. `base` is always a full `http(s)` URL: an empty one, or only a path such as `/media`, is an error.
- `base` must not have a segment `moxyd`, that is most likely a mistake.
- **No URL can belong to two buckets.** `Urls::new` fails if the beginning of the URLs of one bucket, up to the slash after its name, is also the beginning of those of another. This is only possible with different `PublicUrl`s, for example with `https://x.com` for `a` and `https://x.com/a` for `b`, both without `/moxyd`.
- `parse` compares scheme, host, port and path exactly, up to the slash after the bucket. The rest must be a valid path of an object. A query, a fragment or percent-encoding is an error, so a signed URL cannot be stored by mistake.
- **Always pass `scope` for input from a user.** Without it, a URL of another user is accepted, because it does belong to moxyd.
- `Template` and `Variant` exist only for `images`.

## 5. Verifying

```rust
impl Verifier {
    pub fn new(issuers: Vec<Issuer>) -> Result<Self>;

    pub fn read_token(&self, token: &str, now: SystemTime) -> Result<ReadAccess>;
    pub fn write_token(&self, token: &str, now: SystemTime) -> Result<WriteAccess>;
    pub fn delete_token(&self, token: &str, now: SystemTime) -> Result<DeleteAccess>;
    /// `None` if the query has no `sig`: the URL is not signed.
    pub fn signed_url(&self, path: &ObjectPath, query: &str, now: SystemTime) -> Option<Result<UrlAccess>>;
}

impl ReadAccess   { pub fn allows(&self, target: &Target) -> bool; }
impl UrlAccess    { pub fn allowed(&self) -> bool; }                       // read only, for `path`
impl DeleteAccess { pub fn allows(&self, target: &Target) -> bool; }
impl WriteAccess {
    pub fn allows(&self, target: &Target, media: MediaType) -> bool;
    pub fn max_size(&self) -> Option<u64>;
}
// all four: expires_at(), issuer()
```

Verification and permission are separate steps. A failed verification means 401, `allows() == false` or `allowed() == false` means 403. An access type cannot be created in any other way, so unverified data cannot reach `allows`.

`allows` already includes the issuer's rules.

**Signed URLs have no `Target`.** A target is a bucket and a tenant, which is all that a token can name. A signed URL names one object, so it is verified against the whole `ObjectPath`: bucket, tenant, value, type, id and name. The signature is computed over a text with one field of this `ObjectPath` per line, built by the same function that the signer uses. Its order belongs to the protocol (root spec, section 6) and does not follow the URL. The access therefore belongs to exactly the object that the proxy is about to serve, and `allowed` takes no argument that could name another one. It only checks the issuer's rules, with the operation `Read`.

### Order of checks

1. Length: at most 4096 characters, only `[A-Za-z0-9_.-]`.
2. The version. It comes before everything else, because another version may change all that follows.
3. Exactly 6 parts, a valid key id, both times are decimal without a sign or leading zeros.
4. The key id is known.
5. The day of `issued_at` is between today minus the largest maximum lifetime and tomorrow, in UTC. This happens before any key is derived, so made-up times cost nothing.
6. The signature, in constant time.
7. Only now the payload is decoded. Whatever the root spec does not allow is `Malformed`, also if it is signed.
8. `issued_at` is at most 5 minutes in the future.
9. `issued_at < expires_at`, and the lifetime is within the maximum of the issuer for this kind of token.
10. `now < expires_at`.
11. The kind is the expected one: a read token never works for an upload or deletion, and so on.

For signed URLs the same checks apply, as far as they have these parts.

### Signed URL parameters

- `for` is absent or `variants`, any other value is `Malformed`. With it, the path must be a variant of an image, not `_orig`, and line 7 of the signed text is `*` instead of its name. Without it, the name is signed as it is.
- `key`, `iat`, `exp` and `sig` must each occur exactly once, `for` at most once. Numbers are decimal without a sign or leading zeros.
- Other query parameters are ignored and are not covered by the signature. The proxy must not let them change the response.
- `ObjectPath::parse` accepts only a valid object: names, value, UUIDv7 in its usual form and variant name are all checked. There is one parser for requests and for `Urls`.

### Issuer rules

```rust
pub struct Issuer {
    pub name: String,
    pub keys: Vec<IssuerKey>,             // id and secret
    pub max_lifetime: MaxLifetime,        // read, write, delete, url
    pub allow: Vec<Rule>,
}

pub struct Rule {
    pub bucket: String,
    pub tenants: Vec<RuleTenant>,
    pub any_param: bool,
    pub ops: Vec<Op>,                     // Read | Write | Delete
}

pub enum RuleTenant {
    NoTenant,                             // `_default` in the config
    Named(String),
}
```

Access exists if the token, for reading **one** of its grants, and **one** rule both cover the request:

- the rule names the bucket, the target's tenant and the operation. A signed URL counts as reading;
- if the grant covers the target only through `Scope::Any` or `Param::Any`, the rule needs `any_param: true`.

`Verifier::new` fails on an empty list of keys, an invalid or repeated key id (across all issuers), an unknown tenant name format or a maximum lifetime of 0.

It also fails on a **secret that is used twice**, in one issuer or in two. Who knows the secret of one key could otherwise sign as the other, and get the rights of that issuer. A rule with an empty `tenants` or `ops` fails too, because it never matches. An empty `allow` is valid and turns the issuer off.

The types can be deserialized from the config with the `serde` feature. Unknown fields are rejected.

Derived keys are cached per key id and day. The cache is bounded by the check of the day above.

## 6. moxyd_sdk

The crate that a Rust backend uses. **The backend knows only its own terms: bucket, tenant, value, file or image. How URLs, tokens and cookies are built stays inside the SDK.** URLs are opaque strings for it. SDKs in other languages should offer the same.

```rust
let moxyd = Moxyd::new(Config {
    key_id: "backend-1".into(),
    secret: Secret::from_base64(&env)?,
    buckets: vec![Bucket { name: "my-bucket".into(), public_url: PublicUrl { base: "https://media.example.com".into(), with_moxyd: true } }],
    endpoint: Some("http://moxyd:8080".into()),   // only for `exists`: how the backend reaches moxyd, without `/moxyd`
    cookie: Cookie { name: "moxyd_token".into(), domain: Some("example.com".into()) },
})?;

// Everything of one user.
let area = moxyd.bucket("my-bucket")?.tenant_value("users", &user_id)?;   // or .tenant("public"), .no_tenant()
```

| Call | Result |
|---|---|
| `area.cookie(lifetime)` | Complete `Set-Cookie` value for viewing |
| `area.session(lifetime)` | URL and token for the page, if moxyd is on another domain |
| `area.upload_url(media, max_size, lifetime)` | Complete URL for the browser to send a file to |
| `moxyd.check(url)` | The URL belongs to moxyd |
| `area.check(url, media)` | Also to this bucket, tenant, value and type |
| `moxyd.share(url, lifetime)` | The same URL or template with a signature |
| `area.exists(url, media).await` | `area.check`, then asks moxyd whether the object exists |

Only `exists` uses the network.

A new avatar:

```rust
// 1. The page asks where to upload.
let upload = area.upload_url(MediaType::Images, Some(10 << 20), minutes(5))?;
// 2. The page uploads and sends back `url_template` from the answer of moxyd.
let template = area.check(&input, MediaType::Images)?;
if !area.exists(&input, MediaType::Images).await? {      // optional
    return Err(NoSuchImage);
}
db.save(template.as_str());
// 3. Show it: as it is with a cookie, or signed.
let signed = moxyd.share(&template, days(1))?;
```

- For input from a user, call `area.check`, not `moxyd.check`: a URL of another user belongs to moxyd too.
- `check` proves where the URL points, not that the object exists. A made-up id only gives a broken image. Use `exists` where that matters.
- `exists` sends `HEAD …/<type>/<id>` with its own read token for one minute, in the `Cookie` header like a browser. 404 is `false`, anything else unexpected is an error: "moxyd is down" is not "no such object". It has a timeout, and without `endpoint` it returns `InvalidConfig`.
- Requests go only to `endpoint`, never to a URL from user input, and redirects are not followed. Otherwise a user could make the backend call internal services (SSRF).
- `moxyd_auth` is a separate crate, because the proxy uses it too and must not get an HTTP client. TLS is a feature that is off by default, so that a backend in the same network needs no C dependencies.
- Deleting comes in v2.

## 7. Errors

| Error | Side | Meaning |
|---|---|---|
| `InvalidConfig` | both | Bad secret, key id or issuer settings |
| `Random` | `Secret::generate` | The system gave no random bytes |
| `InvalidRequest` | issuing | Bad grant, path or lifetime |
| `NotMoxyd` | URLs | Not a URL of a known bucket and a valid object |
| `Request` | `exists` | moxyd could not be reached or gave an unexpected answer |
| `Mismatch { field }` | URLs | `expect` found another bucket, scope, type or form |
| `TooLarge` | issuing | The token does not fit into a cookie |
| `WrongKey` | issuing | A derived key is used for another day or purpose |
| `Malformed` | verifying | Not a token, or broken parameters |
| `UnsupportedVersion` | verifying | A token of another version, written by a newer SDK |
| `UnknownKey` | verifying | Key id is not in the config |
| `BadSignature` | verifying | Signature does not match |
| `Expired` | verifying | Too old |
| `InvalidLifetime` | verifying | From the future, or too long |
| `WrongKind` | verifying | Another kind of token than the request needs, such as read instead of write |

The client only sees 401. The exact reason goes to the log, together with the key id, but never the token itself.

## 8. Structure

```
src/
  lib.rs
  access/      Target, Grant, Upload, Deletion, Scope, Param, matching
  config/      Issuer, Rule, Op, MaxLifetime
  error/
  keys/        Secret, DerivedKey, UnixDay
  signer/
  token/       text and JSON of a token, conversion to access types
  url/         Urls, ObjectUrl, ObjectPath, signed text, query parameters
  verifier/
testdata/
  vectors.json
```

- `signer` and `verifier` share `keys`, `token` and `url`, but not each other.

## 9. Tests

- **Vectors** below, and in `testdata/vectors.json` for other SDKs.
- **Round trip:** everything a `Signer` issues is accepted by a `Verifier` with the same settings.
- **Tokens:** every row of the table of payloads, and everything that is `Malformed`: areas with no or too many parts, with `null` or `*` in the wrong place, unknown, repeated and `null` fields, invalid names, no action or two, a token with more or fewer parts. Another version is `UnsupportedVersion`. JSON with another order of fields in `write`, or with spaces, is valid if it is signed that way.
- **Kinds:** each of the three tokens is rejected in place of the other two.
- **Scope table** of section 1, every cell, and every combination with issuer rules.
- **Tampering:** any changed bit of a token or a URL is rejected, also in the version, the key id and the times; a token signed with the `url` key and the other way round; parameters repeated, missing or reordered.
- **Time:** the first and last valid second; clock skew of 5 minutes; issued just before and just after midnight UTC; a URL step across midnight; tokens are not rounded.
- **Variants:** one signature works for every name and format, but not for `_orig`, another object or `files`; adding or removing `for` breaks any signature; a request for a variant literally named `*` is rejected.
- **URLs:** `parse` and `build` are inverse. Rejected: another host, scheme or port, `media.example.com.evil.com`, `user@host`, a longer name (`/moxyd2/`, `/my-bucket2/`), the bucket with the `public_url` of another one, `..`, `//`, `%2e`, queries. All of it with and without `with_moxyd`. Buckets whose URLs overlap are refused by `Urls::new`. Every field of `Expected` alone and together.
- **Signed objects:** for one signature, every changed part of the path is rejected: bucket, tenant, value, type, id and name. The same for a tenant or a value that is missing or added. The signed text is compared with one that is written out.
- **Config:** repeated key ids and secrets, empty rules; errors never contain a secret, also not one in the field of the id.
- **Lifetime:** a correctly signed token with a lifetime above the maximum is rejected.
- **Random input** never panics.
- **Secrets** do not appear in `Debug` or in errors.

### Vectors

Secret `00 01 … 1f`, key id `backend-1`, issued at `1798189200` (2026-12-25, day `20812`), expires at `1798192800`.

```
day key    a5daa3565ab1a06613913f4e59e797c7d1fe52ccdd78e50b177a9a0cef5bcaf0
token key  734581795a78a08a9754ccc6a24daed894dc4401b46b716f2844ae2a0428bc42
url key    3722944ea08d296cc69f10d5eaf607d0a426f302146d015c3e9a93d0fb813877
```

Signed URLs, bucket `my-bucket`, id `01a2a995-da60-7000-8000-000000000001`. The last two have empty lines, which are easy to get wrong:

| Tenant | Value | Type | Line 7 | `sig` |
|---|---|---|---|---|
| `users` | `123` | `images` | `small` | `i7tGrZ46aymL-ODzZRizv4VpOJ-Albgyyas6-krr-sM` |
| `users` | `123` | `images` | `small.webp` | `GqCFiBq_cLBTe6yraINdFnRx60oToG8oFw9V3X-GzKY` |
| `users` | `123` | `images` | `*` | `tDjHg0OB4S3FIjIdvj5Fd0Pml6luvXPSRuztlIZiX-Q` |
| `users` | `123` | `images` | `_orig` | `lHVXCPmi_SJOXYPpq0L_ALGf_tZdrSOVhcK0Os6paZ8` |
| `public` | | `images` | `small` | `Ei8KGQ0wh9brpGe3XO2oZlqg4z9P7ZCt4wXTFFcfN5U` |
| |  | `files` | `_orig` | `bhLRYSQB7f8Gw-d3KGfpa-ViQlPBMPYeewxfaLk2Y5k` |

Read token: one grant, `my-bucket`, tenant `users`, value `123`:

```
v1.backend-1.1798189200.1798192800.eyJyZWFkIjpbWyJteS1idWNrZXQiLCJ1c2VycyIsIjEyMyJdXX0.DSJ1hgs1WqrNebXmAIAfTPLcavrpsrEyx0VNPs4_5c0
```

Write token: the same bucket, tenant and value, `images`, at most 1048576 bytes:

```
v1.backend-1.1798189200.1798192800.eyJ3cml0ZSI6eyJ0byI6WyJteS1idWNrZXQiLCJ1c2VycyIsIjEyMyJdLCJ0eXBlIjoiaW1hZ2VzIiwibWF4X3NpemUiOjEwNDg1NzZ9fQ.cYdTUyDtsR6otyecmElIoFJKISYYvdhsfzWYQJluNG4
```

Delete token: the same bucket, tenant and value:

```
v1.backend-1.1798189200.1798192800.eyJkZWxldGUiOlsibXktYnVja2V0IiwidXNlcnMiLCIxMjMiXX0.oRe5iRpgRoxCeLokwykeVQ4j3NiC4luKkGTAdx9-I08
```

Spaces and the order of fields are free, so another SDK can produce other tokens. It is correct if the proxy accepts them. Only key derivation and signed URLs must match exactly.

## 10. Later

- SDKs for other languages.
- One-time write tokens.
- A gRPC endpoint for backends without an SDK.
