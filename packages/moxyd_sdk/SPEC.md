# moxyd_sdk specification

What a Rust backend uses to work with moxyd: upload URLs, cookies, URLs of objects with and without a signature, and uploads from the backend itself.

| In scope | Out of scope |
|---|---|
| Places in terms of the backend: bucket, tenant, value | How tokens and signatures are made: `moxyd_auth` |
| Errors for mistakes before a user sees them | Deciding about access: moxyd does that, always |
| Asking whether an object exists, sending a file as a stream | Reading objects, that is done by the browser |
| Its own config, as a file | Making this file: `moxyd config sdk` |

**Principles**

- **The backend knows only its own terms:** bucket, tenant, value, file or image. URLs, tokens and cookies are opaque strings for it.
- **An id is enough.** The backend stores the id of an object, everything else is built from it. A new `public_url` then changes no stored data.
- **Offline.** Everything is calculated locally. Only `exists`, `check_connection` and `upload` use the network, and all three can be left out with the feature `client`.
- **Never wider than asked.** Access to a whole tenant or bucket has a type of its own, and cannot be passed where one place is expected.
- The config is only for better errors. If it is old or wrong, moxyd still decides correctly, and the worst result is an error that could have been avoided.

```
moxyd_sdk -> moxyd_auth, moxyd_types
```

## 1. Example

```rust
let moxyd = Moxyd::new(Settings {
    config: Config::from_json(include_str!("../moxyd-sdk.json"))?,   // `moxyd config sdk backend`
    secret: Secret::from_base64(&env::var("MOXYD_SECRET")?)?,
    cookie_domain: Some("example.com".into()),
    endpoint: Some("http://moxyd:8080".into()),
})?;

// Everything of one user. The id comes from the session, never from the request.
let area = moxyd.bucket("my-bucket")?.tenant_value("users", &user_id)?;
```

A new avatar:

```rust
// 1. The page asks where to upload. The URL works once.
let url = area.upload_url(MediaType::Images, Some(10 << 20), minutes(5))?;

// 2. The page sends the file there and gets JSON. It sends its `id` to the backend.
let avatar = area.object(MediaType::Images, id)?;
if !avatar.exists().await? {              // optional
    return Err(NoSuchImage);
}
db.save(avatar.id());

// 3. Show it. With a cookie, or if the place is public:
let src = avatar.variant("small")?.to_string();
// or with a signature, for somebody without a cookie:
let src = avatar.variant("small")?.signed(days(1))?;
```

A wrong id from the page is harmless: the place comes from the backend, so the id of another user's image leads to nothing.

After login:

```rust
let cookie = moxyd.cookie([&area, &shared], hours(1))?;       // value of `Set-Cookie`
let cookie = moxyd.remove_cookie([&area, &shared])?;          // after logout
```

## 2. Config

`Config` says what this backend may do. It has **no secret**, so it can be committed next to the code. The secret, `cookie_domain` and `endpoint` belong to the installation and are given separately.

```json
{
  "version": 1,
  "key_id": "backend-1",
  "cookie": "moxyd_token",
  "max_lifetime": { "read": 86400, "read_url": 604800, "write": 3600 },
  "buckets": {
    "my-bucket": {
      "public_url": { "base": "https://media.example.com", "with_moxyd": true },
      "files": {},
      "images": { "variants": { "small": ["jpeg", "png", "webp"] } },
      "no_tenant": { "public": false, "serve_orig": false, "ops": ["read", "write"] },
      "tenants": {
        "users": {
          "parameter": { "name": "user_id", "pattern": "[0-9]{1,20}" },
          "public": false, "serve_orig": true, "ops": ["read", "read_url", "write"]
        }
      }
    }
  }
}
```

| Field | Meaning |
|---|---|
| `max_lifetime` | In seconds, for the operations of the issuer |
| `files`, `images` | Absent if they are not enabled. Always an object, so that fields can be added |
| `variants` | Every format that the variant can have. Which ones one image has, depends on its source |
| `no_tenant`, `tenants` | Only places for which the issuer has at least one operation. In a bucket with `require_tenant`, `no_tenant` has neither `write` nor `write_many`: every upload there would be refused |
| `read_any` | `true` if the issuer may read all values at once (`any_param`). Absent: `false` |

- Made by `moxyd config sdk <issuer>`, see the [spec of `moxyd_cli`](../moxyd_cli/SPEC.md). It can also be written by hand, or built in code: all fields are public.
- Unknown fields are ignored, so an older SDK reads the file of a newer moxyd. `version` changes only if that would be wrong, and an unknown one is an error.
- **When moxyd gets another config,** make the file again. Until then, new tenants and variants are errors in the SDK, and removed ones are 403 or 404 from moxyd.
- SDKs in other languages read the same file.

## 3. API

```rust
/// Cheap to clone, `Send` and `Sync`. So are all types below.
pub struct Moxyd;

pub struct Settings {
    pub config: Config,
    /// Of `key_id`. From `moxyd key generate`.
    pub secret: Secret,
    /// Common parent domain of the site and moxyd. `None`: both have the same host.
    pub cookie_domain: Option<String>,
    /// How the backend reaches moxyd, without `/moxyd`. Only for requests.
    pub endpoint: Option<String>,
}

impl Moxyd {
    pub fn new(settings: Settings) -> Result<Self>;
    pub fn bucket(&self, name: &str) -> Result<Bucket>;

    /// `Set-Cookie` for reading all these places.
    pub fn cookie(&self, areas: impl IntoIterator<Item = impl Into<ReadArea>>, lifetime: Duration) -> Result<String>;
    pub fn remove_cookie(&self, areas: impl IntoIterator<Item = impl Into<ReadArea>>) -> Result<String>;

    /// For the start of the backend, see section 7.
    pub async fn check_connection(&self) -> Result<()>;
}

impl Bucket {
    pub fn no_tenant(&self) -> Result<Area>;
    pub fn tenant(&self, name: &str) -> Result<Area>;
    pub fn tenant_value(&self, name: &str, value: &str) -> Result<Area>;

    /// Every value of a tenant, or the whole bucket. Only for reading, for
    /// example for support staff. Needs `any_param` in the rules of moxyd.
    pub fn whole_tenant(&self, name: &str) -> Result<ReadArea>;
    pub fn whole(&self) -> Result<ReadArea>;
}

/// One place: a bucket, and maybe a tenant with a value.
impl Area {
    /// Complete URL for one upload. `max_size` can only lower the limit of moxyd.
    pub fn upload_url(&self, media: MediaType, max_size: Option<u64>, lifetime: Duration) -> Result<String>;
    /// Can be used until it expires. For imports, needs `write_many`.
    pub fn reusable_upload_url(&self, media: MediaType, max_size: Option<u64>, lifetime: Duration) -> Result<String>;

    /// Sends a file from the backend, see section 5.
    pub fn upload(&self, media: MediaType) -> Upload;

    pub fn object(&self, media: MediaType, id: Uuid) -> Result<Object>;
    /// The same from a URL or a template that somebody else has sent. Fails if it
    /// is not of this place.
    pub fn object_from_url(&self, url: &str, media: MediaType) -> Result<Object>;
}

/// Says where an object is, not that it exists.
impl Object {
    pub fn id(&self) -> Uuid;
    /// With `{variant}`, which the page replaces.
    pub fn template(&self) -> Result<Url>;
    /// `small`, `small.webp` or a tile, `zoom@2_1_0.webp`.
    pub fn variant(&self, name: &str) -> Result<Url>;
    /// `zoom.json`, for a viewer. 404 if the variant has no tiles: the config of
    /// the SDK does not say it.
    pub fn tiles_info(&self, name: &str) -> Result<Url>;
    pub fn orig(&self) -> Result<Url>;
    pub async fn exists(&self) -> Result<bool>;
}

/// Without a signature: `to_string` and `as_str`.
impl Url {
    pub fn signed(&self, lifetime: Duration) -> Result<String>;
}
```

Re-exported: `MediaType` and `Uuid`, and from `moxyd_auth` `Secret`, `Op` and `PublicUrl`, which are in `Config` and in errors. Other types of `moxyd_auth` are not visible, so it can change without breaking backends.

### Checks

Everything that moxyd would refuse, as far as the config knows it:

| Call | Fails if |
|---|---|
| `bucket`, `no_tenant`, `tenant` | The config does not have it, or `tenant` needs a value |
| `tenant_value` | The tenant has no parameter, or the value does not match `pattern` |
| `upload_url`, `upload` | No `write` here, the media type is not enabled, the lifetime is above the maximum |
| `cookie` | No `read` in one of the places, lifetime, see section 4 |
| `object` | The media type is not enabled |
| `variant` | No such variant or format. Files have none |
| `tiles_info` | No such variant. Files have none |
| `orig` | An image without `serve_orig` |
| `exists` | None of `read`, `read_url`, `write` and `write_many` here, if the place is private |
| `signed` | No `read_url` here, lifetime. Signed URLs are rounded up by one hour, this counts too |

In a public place, `signed` returns the URL without a signature: it is not needed, and the URL can be cached longer. So the same code works for both.

`object_from_url` accepts everything that moxyd returns as `url_template` or `orig`, and URLs of variants. A query is refused, so a signed URL cannot be stored by mistake.

## 4. Cookies

One cookie holds a list of places. A page can need several, for example the photos of the user and those of the family.

| Attribute | Value |
|---|---|
| Name | `cookie` of the config |
| `Domain` | `cookie_domain`. Absent if there is none |
| `Path` | The longest common path of all places, for example `/moxyd/my-bucket`, or `/moxyd` for two buckets |
| `Max-Age` | `lifetime` |
| Others | `HttpOnly; SameSite=Lax`, and `Secure` unless a `public_url` is `http`, for development |

- **All places in one call.** A second cookie with the same path replaces the first one.
- `remove_cookie` needs the same places, because a browser removes a cookie only with the same path and domain.
- The host of every `public_url` must be `cookie_domain` or below it, otherwise the browser would drop the cookie. Without a `cookie_domain`, all places must have the same host. Anything else is an error, not a page without images. Use signed URLs for moxyd on another domain, later `_session`.
- A token has at most 3800 characters, enough for about 40 places with a UUID as the value. More is an error.
- It cannot be revoked. Use about an hour, and send a new one with ordinary responses.

## 5. Uploads from the backend

Usually the browser sends a file directly to moxyd: the backend then has no traffic and no open connections. The backend sends it itself if

- it has the file: an import, a generated document, an avatar from another service;
- it has to check something that moxyd cannot, and works as a proxy for writing.

```rust
/// A proxy with its own checks, here with axum.
async fn upload(State(app): State<App>, user: User, body: Body) -> Result<Json<Uploaded>, AppError> {
    app.check_quota(&user).await?;
    let area = app.moxyd.bucket("my-bucket")?.tenant_value("users", &user.id)?;
    let uploaded = area
        .upload(MediaType::Images)
        .max_size(10 << 20)
        .send(body.into_data_stream())
        .await?;
    app.db.save(uploaded.object.id()).await?;
    Ok(Json(uploaded))
}
```

```rust
impl Upload {
    /// If it is known: moxyd then refuses a file that is too large at once.
    pub fn size(self, size: u64) -> Self;
    /// Can only lower the limit of moxyd.
    pub fn max_size(self, max_size: u64) -> Self;

    pub async fn send<S, E>(self, body: S) -> Result<Uploaded>
    where S: Stream<Item = Result<Bytes, E>> + Send, E: Into<BoxError>;
    pub async fn send_bytes(self, body: Bytes) -> Result<Uploaded>;
}

/// `Serialize` gives the same JSON as moxyd, so a page needs no other code for a
/// file that goes through the backend.
#[non_exhaustive]
pub struct Uploaded {
    pub object: Object,
    pub content_type: String,             // detected by moxyd
    pub size: u64,
    pub image: Option<UploadedImage>,     // width, height, variants
}

pub struct UploadedVariant {
    pub formats: Vec<String>,
    /// What a viewer has to know. `None` if it is one image.
    pub tiles: Option<Tiles>,
}

pub struct Tiles { pub size: u32, pub max_zoom: u32, pub width: u32, pub height: u32 }
```

**The stream**

- It is never collected. The next part is taken only when moxyd has taken the last one, so a slow storage slows down the browser and does not fill the memory of the backend.
- It does not have to be `'static`: a field of a form (`multipart`) can be passed directly. `send` therefore polls the stream itself and passes it to `reqwest` through a channel with one place.
- **An error in the stream means that nothing is stored.** So checks that need the whole file, for example a virus scanner or a hash, wrap the stream and return an error instead of its end. After `send` it is too late, because deleting comes only in v2.
- The last part is sent only when the stream has ended. Otherwise moxyd would have everything that `size` says, and an error after it would come too late. If the stream has another size than `size`, nothing is stored either.
- The same if the future of `send` is dropped, for example because the browser has gone.
- If moxyd refuses the file in the middle, for example because of its type, `send` returns at once and does not read the rest.

**Repeating**

- `send` never repeats, the stream is gone.
- `send_bytes` repeats once if the connection breaks. This is safe because the token works only once: if the first attempt was stored after all, moxyd returns the same object. While moxyd is still busy with the first attempt, the second one waits for it, at most 5 seconds.

**Time limits:** 5 seconds to connect. After that at most 2 minutes without any progress, which includes waiting for the answer: moxyd may still be making variants. There is no limit for the whole upload.

moxyd still checks everything itself, as for a browser: the token, the detected type, the size and the image. `Content-Type` of the browser is not passed on, moxyd does not trust it.

## 6. Errors

| Error | Meaning | Whose mistake |
|---|---|---|
| `InvalidConfig(reason)` | Config, secret, `endpoint` or `cookie_domain` | Installation |
| `UnknownPlace(reason)` | No such bucket, tenant, variant or media type in the config | Code, or an old config |
| `NotAllowed { op, place }` | The issuer has no such right here | Code, or the rules of moxyd |
| `LifetimeTooLong { max }` | | Code |
| `InvalidArgument(reason)` | An argument that can never be right: a lifetime or `max_size` of 0, no places for a cookie, a stream with another size than `size` | Code |
| `InvalidValue { parameter }` | The value of a tenant does not match | Data of the backend |
| `NotMoxyd`, `OtherPlace` | `object_from_url`: not a URL of moxyd, or not of this place | **Input of a user** |
| `CookieTooLarge`, `CookieDomain` | Section 4 | Code, installation |
| `Refused(reason)` | `upload`: too large, type not allowed, damaged image, or the stream paused longer than `upload_idle_timeout` of moxyd | **Input of a user** |
| `Busy` | moxyd has too much to do, or is stopping. Try again later | Operation |
| `Body(source)` | `upload`: the stream of the backend failed. Holds the original error | Whoever made the stream |
| `Request(source)` | moxyd did not answer, or not as expected | Operation |
| `Random` | The system gave no random bytes for a token | Operation |

- `Error::is_bad_input()` is `true` for `NotMoxyd`, `OtherPlace` and `Refused`, so that a backend does not answer 500. `Refused` also has the status and the stable `error` of moxyd, such as 415 and `type_not_allowed`, for a backend that passes them on.
- No error contains a token, a signature or the secret. **The text of a `reqwest::Error` contains the whole URL,** and so the token: always `without_url()`. `Debug` of `Settings` and `Moxyd` hides the secret.

## 7. Requests

| Call | Request |
|---|---|
| `exists` | `HEAD <endpoint>/moxyd/<bucket>/…/<type>/<id>` with a signature `for=exists` |
| `check_connection` | The same for a random id, in the first private place |
| `upload` | `POST <endpoint>/moxyd/<bucket>/…/<type>?token=…`, with a token for one use that lives 5 minutes |

- In a public place, `exists` needs no signature.
- `exists`: 200 is `true`, 404 is `false`, everything else is an error: "moxyd is down" is not "no such object".
- `check_connection`: 404 is success. It proves that the secret, the clock and the config fit together. A 401 says "wrong secret for key `backend-1`, or the clocks differ". Without it, a wrong secret would only show as broken images. A 401 or 403 of any request is `InvalidConfig`.
- It needs a value if the place has a parameter, and tries numbers, words and UUIDs until one matches the pattern. If no private place can be used, it asks `/ping`, which only tells whether moxyd answers.
- Requests go only to `endpoint`, never to `public_url` or a URL from somebody else, redirects are not followed, and a proxy from the environment is not used. Otherwise a user could make the backend call internal services (SSRF).
- `exists` and `check_connection`: at most 5 seconds. No retries, the backend knows better whether it wants to wait.

| Feature | Default | |
|---|---|---|
| `client` | On | Everything with requests: `exists`, `check_connection` and `upload`, with `reqwest`. One feature for all three, because they need the same client. Without it, the SDK has no HTTP dependencies |
| `tls` | Off | For an `endpoint` with `https`. Off, so that a backend in the same network needs no C compiler |
| `otel` | Off | Sends `traceparent`, so that moxyd goes on with the trace of the backend |

**Logs and spans.** Every call that asks moxyd has a span at `info` and a line in the log, with `tracing`:

| Field | Example |
|---|---|
| Name of the span | `moxyd upload`, `moxyd exists`, `moxyd check_connection` |
| `place` | `my-bucket/users/123` |
| `object` | `my-bucket/users/123/images/01a2…`, the same text as in the log of moxyd |
| `http.request.method`, `http.response.status_code` | `POST`, `415` |
| `error.type` | `type_not_allowed`, the `error` of moxyd. Or `busy`, `body` (the stream of the backend failed), `request` (no answer), `not_sent` |

- The lines are at `debug`, also for an error: the backend gets it and knows better what it means. Only an upload that is sent again after a broken connection is a `warn`.
- **Never the URL,** a token or a signature.
- What is calculated locally has none of them.
- With `otel`, the header comes from the global propagator of `opentelemetry`, which the backend sets. Its versions of `opentelemetry` and `tracing-opentelemetry` must be the same as here, otherwise nothing is sent. Without `otel`, moxyd starts a trace of its own.

## 8. What other crates have for it

| Crate | What | Why |
|---|---|---|
| `moxyd_auth` | `Serialize` and `Deserialize` for `Op` and `PublicUrl` | Config of the SDK |
| `moxyd_types` | `Parameter` (name and pattern, always for the whole value), behind the feature `pattern` | One rule for both sides. `moxyd_auth` and `moxyd_storage` do not get `regex` |
| `moxyd_config` | `Config::for_sdk(issuer, key_id) -> moxyd_sdk::Config`. It uses `moxyd_sdk` without default features | It fills in the configs of all crates |
| `moxyd_cli` | `moxyd config sdk` | |

## 9. Structure

```
src/
  lib.rs       Moxyd, Settings
  area/        Bucket, Area, ReadArea, checks
  config/      section 2
  cookie/      section 4
  error/
  object/      Object, Url
  request/     section 7, feature `client`
  trace/       logs and spans of section 7, feature `client`
  upload/      section 5, feature `client`
```

## 10. Tests

Those with the real binary are in `moxyd_cli`, `tests/suite/sdk.rs`, because Cargo builds the binary only for its own crate. Here are those without moxyd, and with a small server that answers what moxyd does only seldom.

- **Against the real binary,** with a config from `moxyd config sdk`: every URL, token and cookie that the SDK makes is accepted. What the table of checks refuses, moxyd refuses too, tried with a config that was changed by hand.
- **Avatar:** the example of section 1 from the beginning to the end, also with the id and the template of another user.
- **Tiles:** a scan with a viewer: the answer of the upload, `zoom.json`, and tiles with the signature of the template.
- **Cookies:** paths and domains for one and several places, with and without `with_moxyd`, with a path in `base`. A cookie jar, not a comparison of text. `remove_cookie` removes it.
- **Config:** the example of section 2. Unknown fields, unknown `version`, a hand-written minimal one.
- **`exists`:** 200, 404, 401, 500, a redirect, no answer.
- **`upload`:** a stream with and without `size`, and one that is not `'static`, like a field of a form. A stream that fails at the beginning, in the middle and at the end leaves nothing. Refused in the middle of a slow stream: the error arrives before the stream ends. With a moxyd that stops reading, only the buffers of the system are filled. `send_bytes` with a connection that breaks after the last byte leaves one object.
- **Secrets:** not in any error or `Debug`, also not in errors of `reqwest`.
- **Logs and spans:** fields of a success, a retry and a refusal. `traceparent` in every request belongs to the span of the call. No secret in the log at `trace`, from no crate.
- **Features:** builds without `client`, and then without `reqwest`.

## 11. Later

- `area.session(lifetime)`: URL and token for a page if moxyd is on another domain, together with `_session`.
- Deleting, v2.
- Reading an original as a stream, for example to process it in the backend.
- SDKs in other languages. They need this file, the config of section 2, and the test vectors of `moxyd_auth`.
