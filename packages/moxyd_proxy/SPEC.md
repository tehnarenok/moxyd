# moxyd_proxy specification

HTTP for `moxyd_core`. It translates a request into a call of `Core`, and the result into a response. **It makes no decisions about access or content.**

| In scope | Out of scope |
|---|---|
| Routes, reading credentials from a request | Checking them: `moxyd_core` |
| `Accept`, `Range`, `If-None-Match` | Which format or variant to serve: `moxyd_core` |
| Status codes, `Cache-Control`, CORS, JSON of an upload | How URLs are built and parsed: `moxyd_auth` |
| Slow clients, graceful shutdown | TLS and public HTTP/2: the reverse proxy or CDN in front |
| | Export of logs, metrics and traces: `moxyd_cli` |

What clients see is defined in the root [`SPEC.md`](../../SPEC.md), section 4. This document says how it is implemented, and what is left open there.

## 1. API

```rust
/// Cheap to clone.
pub struct Proxy;

impl Proxy {
    pub fn new(core: Core, config: ProxyConfig) -> Result<Self>;
    /// All routes. The caller can add layers, `moxyd_cli` adds the one for traces.
    pub fn router(&self) -> axum::Router;
    /// Serves until `stop` is ready, then shuts down as in section 8.
    pub async fn serve(self, router: axum::Router, listener: TcpListener, stop: impl Future<Output = ()>) -> Result<()>;
}
```

`PING` is the path `/ping`, for `moxyd ping` and for the layer of `moxyd_cli`, which does not log it.

The caller opens the `listener` at `ProxyConfig::listen` and turns SIGTERM and SIGINT into `stop`. Tests use a free port and a channel.

## 2. Config

```rust
pub struct ProxyConfig {
    pub listen: SocketAddr,               // 0.0.0.0:8080
    pub cookie: String,                   // moxyd_token
    pub cors: Cors,                       // only for unknown buckets
    /// Longest time without progress while a response is sent.
    pub response_idle_timeout: Duration,  // 30s
    /// For all of section 8.
    pub shutdown_timeout: Duration,       // 30s
    pub buckets: HashMap<String, BucketHttp>,
}

pub struct BucketHttp {
    pub public_url: PublicUrl,            // moxyd_auth
    pub cors: Cors,
    pub session: bool,
    pub no_tenant: Caching,               // for objects without a tenant
    pub tenants: HashMap<String, Caching>,
}

pub struct Caching {
    pub cdn: Cdn,                         // None | Revalidate
    pub max_age: Duration,                // 1d
}

pub enum Cors {
    None,
    Origins(Vec<String>),
    Any,                                  // "*", without credentials
}
```

As in `CoreConfig`, nothing means "inherited". `Proxy::new` creates `Urls` of `moxyd_auth` from all `public_url`.

## 3. Requests

`/moxyd` (`moxyd_auth::ROOT`) is removed, and the rest is given to the parsers of `moxyd_auth`. There is no second description of the URL structure in this crate.

| Method | Path after `/moxyd` | Call |
|---|---|---|
| `POST` | `UploadPath` | `Core::upload` |
| `GET`, `HEAD` | `ObjectPath` | `Core::open`, then `Found::read` |
| `HEAD` | An object without a name | `Core::exists`: 200 or 404 |
| `OPTIONS` | Any | Section 6 |
| `GET`, `HEAD` | `/ping`, without `/moxyd` | 200 `pong`. No storage access |

- Everything outside of `/moxyd/`, except `/ping`, is 404. So is a path that no parser accepts. The only exception is `OPTIONS`, which is answered for any path.
- `with_moxyd` changes only the URLs in responses, not the routes.
- A valid path with another method is 405 with `Allow`.
- The path is used as received. Percent-encoded paths are not decoded, so they are 404.
- `DELETE` is 405 until deletion is implemented (v2), `_session` is 404 until it is (later). Both are described in the root spec.

**Credentials** are only collected:

| Field of `Credentials` | From |
|---|---|
| `query` | The whole query |
| `upload_token` | `token` in the query |
| `cookies` | Values of all cookies named `cookie`, at most `MAX_TOKEN_COOKIES = 4` |

- `token` twice is 400.
- `Authorization` is not read. Only deletion and `_session` will need it.
- Unknown query parameters are ignored, for example those of analytics tools.

**`Accept`** becomes a list of formats that are named explicitly and do not have `q=0`. Order and other weights are ignored, because the config sets the preference. Wildcards do not count. Without the header the list is empty.

## 4. Upload

- `Content-Length` becomes `size`.
- `Content-Type` is ignored. A `multipart/form-data` body would be stored as it is, so it is refused with 415 and a message that says to send the file itself.
- `Content-Encoding` other than `identity` is 415.
- The body is passed on as a stream. axum's own body limit is turned off, the limits are in `moxyd_core`.
- **An answer before the end of the body** is sent at once. A task then reads the rest of the body and drops it, because the connection stays open only as long as somebody reads. Otherwise a client that is still sending gets a broken connection instead of the answer.
  - Refused: for at most `REFUSED_BODY_TIMEOUT` (2 seconds).
  - An answer of an earlier upload (200): to the end, because a browser looks at it only then. With the limits of an upload, `upload_idle_timeout` between two parts and `max_size` in total (`Uploaded::repeated`).
  - With `Expect: 100-continue`, if nothing was asked for: nothing is read.

Success is `201`, or `200` if it is the answer of an earlier upload with the same token. The body is then not used. Both have `Cache-Control: no-store` and the JSON of the root spec. URLs in it are built with `Urls::build`.

## 5. Reading

```
open -> error                                  -> status
     -> ETag known and matches                 -> 304, no storage access
     -> read -> ETag was unknown and matches   -> 304, body dropped
             -> 200 or 206
```

- **Tiles** (`zoom@2_1_0.webp`) are read like variants, with the same headers. `zoom.json` is `application/json`, the same object as in the answer of an upload.
- **`If-None-Match`:** a list, compared weakly. `*` is ignored, because without the storage nobody knows whether the object exists.
- **`Range`:** only for `_orig`, with `Accept-Ranges: bytes`. One range. With several ranges, another unit, or an `If-Range` that is not exactly the ETag, the whole file is sent. A range beyond the end is 416 with `Content-Range: bytes */<size>`.
- **`HEAD`** does the same as `GET` and drops the body, so all headers are identical. For a missing variant it generates it.

**Headers of 200, 206 and 304**

| Header | Value |
|---|---|
| `Cache-Control` | Table of the root spec, from `Found::grant` and `cdn` |
| `ETag` | From `Read`, or from `Found` for 304 |
| `Vary` | `Accept` for a variant without an explicit format, `Origin` see section 6 |

`max-age` is the smaller of `max_age` and the time until `Found::expires_at`, rounded down to seconds.

Only 200 and 206: `Content-Type`, `Content-Length`, and for `_orig` `Content-Disposition` with a name: `attachment` for `files`, `inline` for images. The name is `<id>.<extension>`, or `<id>` for an unknown type.

**Every response,** errors included: `X-Content-Type-Options: nosniff`, `Referrer-Policy: no-referrer`.

If the storage fails while the body is being sent, the connection is closed. The client sees that `Content-Length` was not reached.

## 6. CORS

Rules are in the root spec. A layer around all routes, so that no error response is without headers.

- The first segment after `/moxyd` is the bucket. Its `cors` applies, or `ProxyConfig::cors` if there is no such bucket.
- `OPTIONS` with `Access-Control-Request-Method` is a preflight: 204 without a call of `Core`, with `Access-Control-Max-Age` of `PREFLIGHT_MAX_AGE` (1 hour). Every other `OPTIONS` is 204 with `Allow`.
- Request headers: `Content-Type`, `Range`, `If-None-Match`, and `Authorization` once `_session` exists. Exposed: `ETag`, `Content-Range`, `Retry-After`.

Written by hand instead of with `tower-http`, whose layer has one configuration for all buckets.

## 7. Errors

| Error of `moxyd_core` | Status | `error` |
|---|---|---|
| `BadRequest` | 400 | `bad_request` |
| `Unauthorized` | 401 | `unauthorized` |
| `Forbidden` | 403 | `forbidden` |
| `NotFound` | 404 | `not_found` |
| `Timeout` | 408 | `timeout` |
| `AlreadyUsed` | 409 | `already_used` |
| `TooLarge` | 413 | `too_large` |
| `TypeNotAllowed` | 415 | `type_not_allowed` |
| `RangeNotSatisfiable` | 416 | `range_not_satisfiable` |
| `InvalidImage` | 422 | `invalid_image` |
| `Input` | 400, usually nobody receives it | `bad_request` |
| `Busy` | 503, `Retry-After` of `RETRY_AFTER` (5 seconds) | `busy` |
| `Storage`, `Encode`, a panic, and everything unexpected | 500 | `internal` |
| Not from `moxyd_core`: another method, section 3 | 405, `Allow` | `method_not_allowed` |

```json
{ "error": "type_not_allowed", "message": "this type of file is not allowed" }
```

- `error` is stable, `message` is for people. `error` is also in the extensions of the response, as `ErrorCode`, for logs and metrics. Both are texts of this table, never the text of an inner error. The reason of a 401 is only for the operator.
- Always `Cache-Control: no-store`.
- The `match` has no `_` arm, so a new error of `moxyd_core` does not compile without a status.

## 8. Connections and shutdown

**HTTP/1.1 only.** moxyd is behind a reverse proxy or a CDN, and those use HTTP/1.1 to it. With HTTP/2 one slow stream could not be recognized by watching the connection.

- **A client that reads nothing** for `response_idle_timeout` is disconnected. A generated variant is held in memory until it is sent, so such clients could otherwise fill the memory limit of `moxyd_image`. axum and hyper have no such limit; the socket is wrapped, and the timer runs only while a write is waiting. What counts is how much the client has acknowledged, not how much the system has accepted: Linux takes megabytes into its own buffer from which nobody reads. The client is disconnected after one to two timeouts.
- A client that reads very slowly, but does read, is not disconnected. A reverse proxy that buffers responses protects from this.
- Request headers must arrive within `HEADER_TIMEOUT` (10 seconds) after their first byte.
- A connection without a request is closed after `IDLE_TIMEOUT` (75 seconds). This is longer than the 60 seconds after which nginx and most load balancers close it themselves. If moxyd were first, it could close a connection into which they are just sending an upload, and nobody repeats a `POST`.
- The limit for slow uploads is in `moxyd_core`.
- If a client goes away, its request is dropped. Uploads that were received completely and running generations are finished by `Core`.

**Shutdown,** after `stop`, all within `shutdown_timeout`:

1. No new connections, idle ones are closed. A load balancer sees this at `/ping` too, there is no special status for it.
2. Wait for running requests.
3. `Core::shutdown` with the remaining time.
4. Close what is left and log how many.

Docker kills a container 10 seconds after `stop`, so `stop_grace_period` must be longer than `shutdown_timeout`.

## 9. Changes in other crates

| Crate | Change |
|---|---|
| `moxyd_auth` | `UploadPath` and the path of an object without a name, see the spec of `moxyd_core` |
| `moxyd_config` | `ProxyConfig` with the new options |

## 10. Structure

```
src/
  lib.rs       Proxy, router
  config/
  cors/        section 6
  error/       section 7
  request/     credentials, Accept, If-None-Match, Range
  response/    headers, Cache-Control, JSON
  routes/      upload, read, exists, ping
  server/      connections, timeouts, shutdown
```

## 11. Tests

With a real `Core` on a temporary folder. Most call the router directly, section 8 uses real sockets.

- **Every row** of the tables in the root spec, section 4, and of sections 3 and 7 here.
- **304** with a storage that fails on every call. `If-None-Match` as a list, weak, `*`.
- **`Range`:** first and last byte, open and suffix ranges, several, beyond the end, `If-Range`. The same with encryption.
- **Tiles:** an upload with `tiles` in its answer, `zoom.json`, a tile with its headers, 404 outside of the image. One signature for the template opens all of them.
- **`HEAD`** has the same headers as `GET` for every kind of URL.
- **`Cache-Control`** for each combination of grant and `cdn`; `max-age` near the end of the TTL and of a signature. **Nothing private is ever `public` without `no-cache`, except for signed URLs.**
- **CORS:** listed, unlisted and no origin; `"*"`; unknown bucket; the headers on every error; `Vary: Origin` always.
- **Credentials:** 5 cookies, two `Cookie` headers; no token or signature in a response or a log.
- **Refused upload:** the client that is still sending gets the status.
- **Slow client:** stops reading, is disconnected after at most two timeouts, and the memory is free again; with and without `Content-Length`. One that reads slowly is not. Both also on Linux, whose sockets behave differently. A slow generation is not mistaken for a slow client.
- **Shutdown:** a running upload is finished, a new one refused; the timeout is kept.

## 12. Later

- `POST` and `DELETE …/_session`, root spec, section 6.
- `DELETE` of objects, v2.
