# moxyd specification

moxyd is a media proxy in front of object storage. It stores uploads, converts images into variants defined in config, and authorizes requests offline.

The first real use is a private family archive: photos and documents that must stay confidential and must not be lost.

**Principles**

- One service. No database, no queue.
- Storage is accessed through OpenDAL. S3 is the primary target; the filesystem backend is for small installs.
- Only transformations listed in config are possible. No arbitrary resize parameters in URLs.
- Authorization needs only the URL, the token and the config. It happens before any storage access.
- Generating variants on request is the base mechanism. Upload-time generation is only a warm-up.

## 1. Concepts

| Term | Meaning |
|---|---|
| Storage | Named backend (`s3`, `fs`) |
| Bucket | Top-level namespace, bound to one storage |
| Media type | `files` (stored as is) or `images` (has variants). Off unless enabled |
| Tenant | Class of objects inside a bucket, declared in config. Sets access and TTL |
| Tenant parameter | Optional value inside a tenant, e.g. a user id. Not declared in advance; there can be hundreds of thousands |
| Object | One upload, identified by a UUIDv7 that **only the proxy generates** |
| Variant | Named image transformation, stored in one or more formats |
| Tiles | A variant that is cut into squares, in several sizes, for viewers of large images. See section 5 |

## 2. Config

```yaml
server:
  listen: 0.0.0.0:8080
  public_url:                    # how clients reach moxyd. Buckets can override
    base: https://media.example.com   # always a full URL. Required here or in every bucket
    with_moxyd: true             # default. false: a reverse proxy adds `/moxyd`, see section 4
  cookie: moxyd_token
  cors:
    origins: [https://app.example.com]   # sites whose scripts may call moxyd, default: none. Buckets can override
  response_idle_timeout: 30s     # disconnect clients that stop reading
  shutdown_timeout: 30s

storages:
  my-storage:
    type: s3
    endpoint: ${S3_ENDPOINT}
    bucket: media
    access_key: ${S3_ACCESS_KEY}
    secret_key: ${S3_SECRET_KEY}
    prefix: prod                 # optional key prefix

encryption:
  active_key: 1                  # used for new objects
  keys:                          # keep every key that was ever active
    - id: 1
      key: ${MOXYD_KEY_1}        # 32 random bytes, base64

issuers:
  backend:
    keys:
      - id: backend-1
        secret: ${BACKEND_SECRET}  # 32 random bytes, base64
    max_lifetime:                # defaults
      read: 24h
      read_url: 7d               # signed URLs
      write: 1h
    allow:
      - bucket: my-bucket
        no_tenant: true          # objects without a tenant. Default: false
        tenants: [users]         # and these tenants. Default: none
        any_param: false         # may it issue read tokens for all users at once
        ops: [read, read_url, write]

image_processing:                # shared by all buckets
  max_jobs: 4                    # threads for images. Default: CPU cores - 1, at least 1
  max_job_threads: 2             # of one image, if they are free. Default: half of max_jobs
  max_memory: 1GiB
  max_job_memory: 512MiB         # default: half of max_memory
  max_queue: 16
  queue_timeout: 30s

limits:                          # shared by all buckets
  upload_memory: 256MiB          # images being uploaded, not decoded
  source_memory: 256MiB          # originals being read for a variant, not decoded
  file_uploads: 32               # uploads of files at once
  variant_wait: 50s              # longest wait for a missing variant. Keep it below the limit of the reverse proxy
  max_waiting_variants: 1000     # missing variants that wait at once
  upload_idle_timeout: 30s       # longest pause within an upload
  image_upload_timeout: 5m       # whole upload of an image
  image_storage_timeout: 60s     # one read or write of an image in the storage

buckets:
  my-bucket:
    storage: my-storage
    access: private              # private (default) | public
    public_url: { base: https://my-bucket.example.com }   # replaces server.public_url for this bucket
    cdn: none                    # none (default) | revalidate, see section 4
    max_age: 1d                  # how long browsers and CDNs keep public files and signed URLs
    cors:                        # replaces server.cors for this bucket
      origins: [https://admin.example.com]
    session: false               # true: enable `_session` for this bucket, see section 6
    ttl: never                   # duration | never (default)
    require_tenant: false        # true: reject uploads without a tenant
    encryption: true             # false by default

    files:
      enabled: true
      max_size: 100MiB
      allow: [pdf, zip, mp4]     # detected type; omit to allow all
      unknown: deny              # deny | allow, when no signature matches, such as text. Default: deny with `allow`, otherwise allow

    images:
      enabled: true
      max_size: 20MiB
      max_pixels: 50000000
      serve_orig: false          # default; tenants can override
      quality: { jpeg: 80, webp: 75 }   # defaults; variants can override
      variants:
        small:
          width: 128
          height: 128
          fit: cover             # cover | pad | inside
          mode: default_sync     # sync | default_sync | lazy
          formats:
            png: [webp, png]
            "*": [webp, jpeg]
        optimized:               # no size: same size, new format, no metadata
          quality: { webp: 85, jpeg: 88 }
          mode: lazy
          formats:
            "*": [webp, jpeg]

    tenants:
      users:
        parameter:
          name: user_id
          pattern: "[0-9]{1,20}"
        access: private
        ttl: 90d
        images:
          serve_orig: true
      public:
        access: public
```

Minimal config for a private archive (each bucket is one shared space):

```yaml
server:
  public_url: { base: https://media.example.com }
storages:
  main: { type: fs, path: /data }
encryption:
  active_key: 1
  keys: [{ id: 1, key: "${MOXYD_KEY_1}" }]
issuers:
  app:
    keys: [{ id: app-1, secret: "${APP_SECRET}" }]
    allow: [{ bucket: family, no_tenant: true, ops: [read, read_url, write] }]
buckets:
  family:
    storage: main
    encryption: true
    files: { enabled: true }
    images:
      enabled: true
      serve_orig: true           # otherwise original photos cannot be downloaded
      variants:
        preview: { width: 512, height: 512, fit: inside, mode: default_sync, formats: { "*": [jpeg] } }
```

**Rules**

- `public_url` has no default. Without one in the server, every bucket needs its own.
- `public_url` of a bucket **replaces** the one of the server as a whole, so `with_moxyd` is `true` again if the bucket does not repeat it.
- `access`, `cdn`, `max_age` and `ttl` are inherited from the bucket when absent in a tenant. `never` is explicit; `null` is a config error.
- Objects without a tenant use the settings of the bucket. In issuer rules they are `no_tenant: true`. A rule needs that or at least one tenant.
- **Users never need internal names.** What starts with `_` belongs to the storage layout (section 3). It is invalid in the config and does not appear in user documentation, output of commands, logs or error messages. Only `_orig` and `_session` are also parts of URLs, and those come ready from moxyd or the SDK. One exception: errors of the storage, in logs and in the output of commands, may contain the path of a file, so that whoever runs moxyd can find it. Clients never get it.
- Bucket, tenant and variant names match `[a-z][a-z0-9_-]*`. A leading `_` is reserved for moxyd, so tenants may be called `files`, `images` or `default`. No other names are forbidden.
- `pattern` is matched against the whole value. Regardless of it, values are limited to 128 bytes of `[A-Za-z0-9._-]` and cannot be `.`, `..` or `_`.
- `public_url.base` is a full `http(s)` URL, never only a path, without a trailing slash, query or fragment. It can have a path, but no segment `moxyd`, that is what `with_moxyd` is for. moxyd uses `public_url` only to build URLs and cookie paths, never to route requests, and it ignores the `Host` header for this.
- `cors.origins` are exact: scheme, host and port, without a path.
- `cors` of a bucket **replaces** the one of the server, it does not add to it. An empty list allows no site. Tenants cannot override it.
- `"*"` is allowed only in a bucket and only alone. In `server.cors` it is a config error.
- `session` requires at least one exact origin for the bucket, its own or from the server.
- `images.max_size` and `images.max_pixels` take one value or one per source format, such as `{ tiff: 500MiB, "*": 20MiB }`. Formats that are not listed get `"*"`, and without it the default. The largest `max_size` must fit into `limits.source_memory`, and the largest one except TIFF into `limits.upload_memory`.
- `images.serve_orig` allows downloading original images. It is off by default and inherited from the bucket when absent in a tenant. When off, `_orig` returns 404 without a storage access. Originals in `files` are always available.
- Invalid config stops startup. This includes unknown fields at any level: with a typo such as `encrypton: true`, files would otherwise be stored unencrypted without a warning.

**Changing config on live data**

- A TTL change applies to existing objects. Shortening it expires them immediately.
- Renaming a tenant, or adding or removing its `parameter`, changes keys and makes old objects unreachable. It needs a migration.
- `moxyd config diff <old> <new>` finds such changes before they are deployed, and can stop CI.

## 3. Storage layout

```
<prefix>/moxyd_data/<bucket>/<tenant | _default>/<_files | _images>/<aa>/<bb>/<cc>/<dd>/<uuid7>/<param | _>/
    _orig
    _meta
    <variant>_<fingerprint>.<format>
    <variant>_<fingerprint>.tiles
```

Example:

```
prod/moxyd_data/my-bucket/users/_images/01/a2/a9/95/01a2a995-da60-7…/123/_orig
```

- Segments starting with `_` are set by moxyd, never by config: `_default` means no tenant, `_files` and `_images` are media types, and `_` alone means no parameter.
- `aa/bb/cc/dd` are the first four bytes of the UUIDv7. They are a **time partition**, not a hash: one `dd` folder covers about 65.5 seconds.
- `fingerprint` is a short hash of the variant settings, output format and pipeline version. Changing a variant produces new keys, so stale results are never served from storage. It never appears in URLs: clients use only variant names from the config, such as `small`. All tiles of an image are in one file for each format, see [`moxyd_image`](packages/moxyd_image/SPEC.md#5-tiles).

`_meta` is a versioned, immutable record: bucket, tenant, parameter, detected type, size, SHA-256 of the content and image dimensions. If its bucket, tenant or parameter does not match the URL, the proxy returns 404. It is written last, so **an object exists only if `_meta` exists**.

**No caches.** moxyd keeps no files or metadata in memory or on disk. Put a CDN in front of it for repeated reads.

## 4. HTTP API

`<scope>` is empty, `<tenant>` or `<tenant>/<param>`, depending on the config. `<type>` is `files` or `images`.

- Object URLs are parsed by segment count: the last three segments are always `<type>/<id>/<name>`, and what precedes them is the scope. A tenant named `images` is therefore not ambiguous. For uploads and single deletion the same applies to `<type>` and `<type>/<id>`, and for existence checks to `<type>/<id>`.
- Objects without a tenant have only the address without a tenant, internal names are not accepted.
- **moxyd always listens at `/moxyd/<bucket>/…`.** The segment `moxyd` is fixed. It separates objects from service URLs such as `/ping`, which are for the inside and need not be public.
- URLs for clients are `<base>/moxyd/<bucket>/…`, or `<base>/<bucket>/…` with `with_moxyd: false`.
- If clients use other URLs than moxyd itself, a reverse proxy rewrites them, and `public_url` only tells moxyd how they look outside:

```nginx
# base: https://example.com/media
location /media/moxyd/ { proxy_pass http://moxyd:8080/moxyd/; }

# base: https://media.example.com, with_moxyd: false
location / { proxy_pass http://moxyd:8080/moxyd/; }
```

| Request | Purpose | Token |
|---|---|---|
| `POST /moxyd/<bucket>/<scope>/<type>?token=…` | Upload, raw body | Write, also in a public place |
| `GET, HEAD /moxyd/<bucket>/<scope>/<type>/<id>/_orig` | Original, supports `Range`. For images only if `serve_orig` is on | Read or signed URL, if private |
| `HEAD /moxyd/<bucket>/<scope>/<type>/<id>` | Check that an object exists, reads only `_meta`. There is no `GET` | Read or a signature `for=exists`, if private |
| `GET, HEAD /moxyd/<bucket>/<scope>/images/<id>/<variant>` | Variant, format chosen by `Accept` | Read or signed URL, if private |
| `GET, HEAD /moxyd/<bucket>/<scope>/images/<id>/<variant>.<format>` | Variant in an explicit format | Read or signed URL, if private |
| `DELETE /moxyd/<bucket>/<scope>/<type>/<id>` | Delete an object | Delete |
| `GET, HEAD /ping` | For Docker and load balancers: 200. During shutdown moxyd accepts no connections. Not under `/moxyd` | None |
| `POST /moxyd/<bucket>/_session` | Store a read token as a cookie (needs `session`) | Read, in `Authorization` |
| `DELETE /moxyd/<bucket>/_session` | Remove this cookie | None |

There is no request for listing, and none to delete everything of one user. Backends keep the URLs of their objects themselves and delete them one by one; `moxyd list` reads the storage directly.

### Upload

1. Verify the write token and match it against the URL. If it works only once and was used before, return the answer of that upload with 200 instead of 201, without reading the body (section 6).
2. Read the first bytes, detect the type by signature and apply `allow` / `unknown`. The client's `Content-Type` is not trusted.
3. Generate the UUIDv7.
4. Files: stream into `_orig`, then write `_meta`.
5. Images: collect in memory and generate variants according to `mode`. A damaged image is refused before anything is stored. Then write `_orig` and the variants, and `_meta` last. A variant that is too large or fails to be stored does not fail the upload; it is generated on first request.
6. TIFF files can have hundreds of megabytes, so they are not collected: stream into `_orig` like a file, then read the description of the image back and check it. If anything is wrong, delete the object. Variants with `sync` and `default_sync` are made right after the answer, and whoever asks for one earlier waits for it.

```json
{
  "id": "01a2a995-da60-7…",
  "content_type": "image/png",
  "size": 48213,
  "width": 1024,
  "height": 768,
  "url_template": "https://my-bucket.example.com/moxyd/my-bucket/users/123/images/01a2a995-da60-7…/{variant}",
  "variants": {
    "small": { "formats": ["webp", "png"] }
  }
}
```

For `files`, and for `images` with `serve_orig` on, the response also contains `"orig": "…/_orig"`. `files` have no `url_template` and no `variants`.

A variant with `tiles` has one more field, see section 5.

**URL template.** The client replaces `{variant}` with the name of a variant, such as `small`, `small.webp` or `zoom@4_0_0.webp`. A backend can store the template instead of one URL per variant. It must be replaced before the URL is parsed, because parsers escape the braces. Store it without a signature, since signatures expire.

A client can report a wrong id or a wrong template to the backend. The backend must check it before storing it, without a request: does the URL belong to moxyd, and to the expected bucket, tenant, parameter value and type? The SDK does this. To make sure that the object exists, it can also send `HEAD …/<type>/<id>`. A wrong id is harmless even without that: the parameter is part of the path, so another user's id returns 404. Other data from the browser, such as the dimensions, is not verified.

### Read

1. Parse the URL and check access.
2. Compute expiry from the UUIDv7 and the TTL. Expired objects return 404 even if they are still stored.
3. Answer `304` if `If-None-Match` matches, without a storage access.
4. For a variant, read its file directly, without `_meta`: the path already holds the bucket, tenant and parameter, and the format gives the type. If the file is missing, load `_meta`, then generate, store and return it. A tile is a part of its file: read the start with the index, and then the tile, if it was not already in there.
5. For `_orig`, load `_meta` for the type, in parallel with the file.

### Response headers

- Format chosen by `Accept`: `Vary: Accept`, with a separate `ETag` per format.
- `ETag` is a hash of the UUID and the file name, which includes the fingerprint for variants. It needs no storage access.
- `Cache-Control` is set as below. `max-age` is `max_age` of the config, but never exceeds the remaining TTL or the remaining lifetime of a signed URL. Variants are not `immutable`, because their settings can change. Errors are sent with `no-store`.
- Always `X-Content-Type-Options: nosniff`. `files` are sent with `Content-Disposition: attachment` and the name `<id>.<extension>`. moxyd does not store the name that a file had on the user's device. Serve moxyd from a separate domain where possible.

| Access | `Cache-Control` |
|---|---|
| Public | `public, max-age=…` |
| Signed URL | `public, max-age=…` |
| Token, `cdn: none` | `private, no-cache` |
| Token, `cdn: revalidate` | `public, no-cache` |

### CORS

`<img>` works without CORS. Scripts need it as soon as the site and moxyd have different origins, and `app.example.com` and `media.example.com` already do. In practice this means every upload from a browser.

- The bucket is known from the URL, also for `OPTIONS`. Its own `cors` applies, or `server.cors` if it has none. The same goes for `<bucket>/_session`. Unknown buckets use `server.cors`.
- Only the listed sites get `Access-Control-Allow-Origin`, always with the exact origin and `Access-Control-Allow-Credentials: true`. Others get no CORS headers.
- With `"*"` the header is `Access-Control-Allow-Origin: *`, never with `Allow-Credentials`. Scripts of any site can then read public files, but nothing through the user's cookie.
- `OPTIONS` is answered without a token. Allowed are the methods of section 4, the headers `Authorization` (only for `_session`), `Content-Type`, `Range` and `If-None-Match`, and scripts may read `ETag`, `Content-Range` and `Retry-After`.
- Error responses carry the same headers, otherwise a script cannot see the status.
- If exact origins apply, every response has `Vary: Origin`, also when the request has no `Origin`. A CDN must respect it or add the CORS headers itself.
- CORS is not access control. Tokens are still checked.

### Private objects behind a CDN

**Experimental, not tested with a real CDN yet.** With `cdn: revalidate`, the CDN stores private objects but asks moxyd before every response. It forwards the client's token with `If-None-Match`; moxyd checks access and TTL and answers `304`, `401`, `403` or `404`. The file itself is sent only once. This saves traffic and S3 requests, but not the round trip to moxyd.

- It is off by default because **a wrongly configured CDN serves private files to anyone**. Test it: a second request without a token must return 401.
- A deleted object is still served to those with access until it is purged from the CDN, because `304` does not look at the storage.
- The CDN must forward the token cookie, but not make it a part of the cache key.
- Use URLs with an explicit format, such as `small.webp`. Many CDNs ignore `Vary: Accept`.

| CDN | Setup |
|---|---|
| Cloudflare | Origin Cache Control on (always on below Enterprise). A cache rule for URLs without a file extension, such as `_orig` |
| CloudFront | Minimum TTL 0, otherwise `no-cache` is ignored. Maximum TTL above 0. Token forwarded with an origin request policy |
| nginx | Does not store `no-cache` responses by default. Use `auth_request` to moxyd with its own cache |

### Errors

| Code | When |
|---|---|
| 400 | Malformed request, or no tenant while `require_tenant` is on |
| 401 | Token or signature missing, invalid or expired |
| 403 | Token or signature valid but does not cover the request |
| 404 | Unknown, deleted or expired object; unknown bucket, tenant or variant; a tile outside of the image; image original with `serve_orig` off |
| 405 | Method not supported for this URL |
| 408 | Upload too slow |
| 409 | The write token was already used, and there is no answer to repeat. The client needs a new token |
| 413 | Size or pixel limit exceeded |
| 415 | Type not allowed |
| 416 | Range starts beyond the end of the file |
| 422 | Image cannot be decoded |
| 500 | The storage failed or a stored file is damaged |
| 503 | Too many uploads at once, too many variants wait or waited too long, or moxyd is shutting down; sent with `Retry-After` |

## 5. Images

**Modes**

| `mode` | Generated at upload |
|---|---|
| `sync` | All formats |
| `default_sync` | First format in the list |
| `lazy` | Nothing |

**Format selection.** `formats` maps the source format to an ordered list of outputs; `"*"` covers the rest. The first entry is preferred, the last is the fallback. The proxy returns the first format named **explicitly** in `Accept`. Wildcards such as `image/*` do not count, otherwise browsers would never receive WebP from a list containing JPEG. If nothing matches, it returns the fallback. Formats that do not fit the image are skipped: WebP is limited to 16383 pixels per side, and a large image can need more than `max_job_memory` in one format and not in another. The response of an upload lists only formats that fit.

**Transformations** (size, `aspect`, `fit`, `position`, `background`, `enlarge`, `quality`) and the processing limits are defined in [`packages/moxyd_image/SPEC.md`](packages/moxyd_image/SPEC.md).

**Processing**

- EXIF orientation is applied and metadata is stripped from variants. `_orig` is stored untouched, including any GPS data, so enabling `serve_orig` exposes it.
- Transparent images are flattened onto `background` for JPEG, white by default. Animated images use the first frame.
- Inputs: JPEG, PNG, GIF, WebP, HEIC, TIFF. SVG is not supported. What a TIFF may contain is in the [spec of `moxyd_image`](packages/moxyd_image/SPEC.md#tiff).
- **Missing variants wait in a line.** A page with a hundred new images gets all of them, one after another, and not an error for most. Who waits holds no memory. After `variant_wait` the answer is 503, but the image is still made, so a reload shows it.
- Pixel limits are checked before decoding. One queue per process limits memory and parallel jobs. Concurrent requests for one variant share one generation per process. Replicas may duplicate work; the result is the same key.

**Tiles.** To look at a large image, such as a scanned map, in a viewer that loads only what is on the screen:

```yaml
limits:
  source_memory: 512MiB          # must hold the largest original
image_processing:
  max_memory: 2GiB               # one image gets half of it, enough for 200 megapixels

buckets:
  maps:
    storage: main
    images:
      enabled: true
      max_size:   { tiff: 500MiB, "*": 20MiB }
      max_pixels: { tiff: 200000000, "*": 50000000 }
      variants:
        small: { width: 128, height: 128, mode: default_sync, formats: { "*": [webp] } }
        zoom:
          tiles: 512             # side of a tile in pixels, 128 to 1024
          mode: default_sync
          formats: { "*": [webp] }
```

- `mode`, `formats`, `quality` and `background` work as in other variants. With `width` or `height` the image is not cut larger than this, otherwise the largest level has the size of the original. `aspect`, `fit`, `position` and `enlarge` are config errors: a viewer shows the whole image.
- We recommend 512. With 256 there are four times as many requests.
- **All tiles are made together.** With `lazy`, the first request for any tile makes all of them, and first waits until the original is read. If that takes longer than `variant_wait`, the answer is 503, while the work goes on. For large scans use `default_sync`.
- **Another size of tiles needs another name of the variant,** for example `zoom2`. The URLs of tiles stay the same, but show other parts of the image, and browsers and CDNs keep the old ones for `max_age`. The same is true for `width` and `height`, if there are images larger than that. `moxyd config diff` reports both.
- **Tiles are cut for one image at a time,** so that several scans do not hold up ordinary images. For this, `max_jobs` must be at least 2. The default is one less than the CPU cores, so with 1 or 2 cores there is only one thread, and all other images wait until a scan is done.

One tile is `<z>_<x>_<y>` after the name of the variant:

```
GET /moxyd/<bucket>/<scope>/images/<id>/zoom@<z>_<x>_<y>.webp
```

- `z` is the level. 0 is the whole image in one tile, and every next level is twice as large. The last one is `max_zoom`.
- `x` is the column from the left and `y` the row from the top, both from 0. Numbers have no leading zeros, so that a tile has one URL.
- Tiles at the right and at the bottom can be smaller.
- Without `.webp`, `Accept` decides, as for every variant.
- 404: a tile outside of the image, `zoom` without a tile, and a tile of a variant without `tiles`. The file with all tiles is never sent.

A photo with 4284×5712 pixels and `tiles: 512`:

| z | Size | Tiles |
|---|---|---|
| 0 | 268×357 | 1 |
| 1 | 536×714 | 2×2 |
| 2 | 1071×1428 | 3×3 |
| 3 | 2142×2856 | 5×6 |
| 4 | 4284×5712 | 9×12 |

**The address is one name of a variant,** so `url_template`, tokens and cookies work as always, and one signature for the template (`for=variants`) opens all tiles. A signature for `zoom` alone does not.

The answer of an upload has what a viewer needs:

```json
"variants": {
  "zoom": {
    "formats": ["webp"],
    "tiles": { "size": 512, "max_zoom": 4, "width": 4284, "height": 5712 }
  }
}
```

`GET …/images/<id>/zoom.json` returns the same object for an image that is already there. It makes no tiles. For other variants it is 404.

```js
OpenSeadragon({
  id: "viewer",
  tileSources: {
    width: 4284, height: 5712, tileSize: 512, maxLevel: 4,
    getTileUrl: (z, x, y) => urlTemplate.replace("{variant}", `zoom@${z}_${x}_${y}.webp`),
  },
});
```

A viewer asks for 10–20 tiles at once. Browsers open only 6 connections with HTTP/1.1, so the reverse proxy should speak HTTP/2.

**Codecs.** v1 is pure Rust, with no C dependencies. Decoders and encoders sit behind traits.

| Format | Input | Output |
|---|---|---|
| JPEG, PNG | `image` | `image` |
| GIF | `image`, first frame | no |
| WebP | `image` | `oxideav-webp` (lossy, default effort, no default features) |
| HEIC | `zune-heic` | no |
| TIFF | `tiff`, first image. JPEG inside of it: `zune-jpeg` | no |

- Colors are converted to sRGB using the embedded profile. iPhone photos are usually Display P3.
- **WebP encoder.** `oxideav-webp` matches libwebp in size and quality in our measurements and takes about 1.4 s for a 12-megapixel image on one thread, against 1.0 s for libwebp. Fallback if it causes trouble: `webp` (libwebp, needs a C compiler). Rejected: `webp-rust` (slow, returns errors for some ordinary images), `zenwebp` (AGPL or commercial), `heifer-webp-enc` (first released on 2026-12-24).
- `oxideav-webp` and `zune-heic` are young. Before relying on them, test them on real photos, including iPhone originals and damaged files. A decoder panic must fail only that request.
- Replacing an encoder bumps the pipeline version in the fingerprint, so variants are regenerated on request. Stored originals are not affected.

## 6. Authorization

Backends sign access offline with a shared secret, in the style of AWS Signature V4. Each backend has its own secret, and the secret itself never signs anything: signing keys are derived from it. Tokens are signed, not encrypted, so they must not contain secrets.

**Effective access = signed permissions ∩ issuer's `allow` rules.** The SDK cannot enforce its own limits offline, so the proxy does.

| | Read token | Write token | Delete token | Signed URL |
|---|---|---|---|---|
| Carried in | Cookie. `Authorization` only for `_session` | `token` query parameter | `Authorization: Bearer` only | `key`, `iat`, `exp`, `sig` and optional `for` query parameters |
| Held by | Browser, backend | Browser, for minutes | Backend only | Anyone with the link |
| Allows | Reading everything in a list of grants | Upload to one bucket, scope and media type | Deleting in one bucket and scope | `GET` and `HEAD` of one exact path, or of all variants of one image |
| Needs in `ops` | `read` | `write`, or `write_many` if it can be used more than once | `delete` | `read_url` |
| Default maximum lifetime | 24 hours | 1 hour | 5 minutes | 7 days |

**Each operation stands for one kind of access,** and none includes another:

| `ops` | What the issuer can hand out |
|---|---|
| `read` | Read tokens: everything of one user, a tenant or a bucket |
| `read_url` | Signed URLs, each for one object |
| `write` | Write tokens for one upload |
| `write_many` | Write tokens that can be used until they expire, for scripts and imports |

With only `read_url`, a backend cannot hand out wide access, not even by mistake. With only `read`, nobody can make a link that can be passed on. This protects only partly if a secret leaks: who knows the id of an object can sign a URL for it. Ids are random, and there is no list of objects over HTTP.

**One token, one action.** A cookie can only read, so another site cannot use it to upload or delete (CSRF).

The Rust implementation is described in [`packages/moxyd_auth/SPEC.md`](packages/moxyd_auth/SPEC.md).

### How a backend uses them

The backend never asks moxyd for a token. It signs them itself; the two only share the secret, made once with `moxyd key generate`. What else it has to know, such as `public_url` and its rights, `moxyd config sdk` writes into a file for the SDK.

**URLs are opaque for a backend.** It works in its own terms: bucket, tenant, value, file or image. The SDK builds and checks upload URLs, cookies, signatures and object URLs; the details below are for SDK authors.

- The paths of cookies below are for `https://media.example.com/moxyd/…`. They must be what the browser sees: with a path in `base` they start with it, and with `with_moxyd: false` they have no `/moxyd`, so that `Path=/moxyd` becomes `Path=/`.
- **Viewing.** After login the backend sets the read token as the cookie `server.cookie`, for one tenant value such as `users/123`: `Domain=<common parent domain>; Path=/moxyd; HttpOnly; Secure; SameSite=Lax`. One cookie covers all files of the user. It cannot be revoked before it expires, so issue it for about an hour and renew it. If several backends share the parent domain, each uses `Path=/moxyd/<bucket>`, otherwise they overwrite each other's cookies.
- **Upload.** The backend checks the user's rights and returns an upload URL with a write token that lives a few minutes. The browser sends the file directly to moxyd and gets an id. A backend that has the file itself, or has to check it first, can also send it as a stream. The backend checks what the browser reports before saving it (section 4).
- **Sharing one object.** The backend returns a signed URL or a signed template for all variants.
- **Deleting.** The backend makes a delete token and sends the request itself. The browser never sees this token.

### Several cookies

A browser can send several cookies with the name `server.cookie`, for example one for `/moxyd` and one for `/moxyd/<bucket>`. Their order means nothing.

- Access is given if **one** of them is valid and covers the request. Grants of different tokens are not combined.
- If none does: 403 if at least one is valid, otherwise 401.
- Only the first `MAX_TOKEN_COOKIES = 4` are checked, so that a request cannot cause unlimited work. This is a constant in `moxyd_proxy`, not a config option: more than two are not expected.

### moxyd on another domain

A backend at `example.com` cannot set a cookie for `media.net`. With `session: true` in the bucket, moxyd sets it itself. The backend sends the page the token and the URL to call, so the page does not have to know anything about moxyd:

```js
// From the backend: { url: "https://media.net/moxyd/app/_session", token: "…" }
await fetch(url, {
  method: "POST",
  headers: { Authorization: `Bearer ${token}` },
  credentials: "include",       // otherwise the browser drops the cookie
});
```

- moxyd verifies the token and answers `204` with `Set-Cookie: <server.cookie>=<token>; Path=<path of the bucket for clients>; Max-Age=<rest of its lifetime>; HttpOnly; Secure; SameSite=None; Partitioned`. After that `<img>` works as usual. The page renews the cookie the same way before it expires.
- The cookie is valid for one bucket. Sites with different buckets do not overwrite each other's cookies. A page that uses several buckets calls the URL of each.
- Only read tokens with a grant for this bucket are accepted, otherwise 403. They are taken only from the `Authorization` header, never from the URL.
- `Origin` must be one of the exact origins of the bucket, otherwise 403, for `DELETE` too. Without this, another site could replace the user's cookie.
- `Partitioned` is needed because browsers block ordinary third-party cookies. The cookie then belongs to one pair of site and moxyd, so other sites cannot embed private images with it.
- Supported by Chrome 114, Firefox 141, Safari 26.2 and later. Older Safari versions do not store the cookie. Use signed URLs there, or a common parent domain.
- The script of the page sees the token, unlike a cookie set by the backend. Keep its lifetime short.

**Prefer a common parent domain** such as `media.example.com`. It works in every browser and does not need this.

### Key derivation

```
day_key     = HMAC-SHA256("moxyd1" || secret, decimal(day))   // day = issued_at / 86400, for example 20812
signing_key = HMAC-SHA256(day_key, purpose)                     // "token" or "url"
```

- A leaked signing key works for one day and one purpose. A backend can hand it to a less trusted service instead of the secret.
- The proxy rejects anything whose lifetime exceeds `max_lifetime`, or whose `issued_at` is more than 5 minutes in the future. Without the first check a leaked day key would never expire.
- The proxy holds the secrets too, so a leak of its config allows forging access. That config already holds the encryption keys and needs the same protection.
- Every key has its own secret. moxyd does not start if a secret is used twice, because who knows the secret of one key could sign as the other.
- Rotation: add a key with a new `id` and a new secret, switch the backend, remove the old key. Removing a key revokes everything it signed.
- Signatures are compared in constant time.

### Signed URLs

Give read access to one object without a cookie. They are never used for uploads or deletion. There are two forms, for one exact URL and for all variants of an image, and a third one that only asks whether the object exists:

```
https://my-bucket.example.com/moxyd/my-bucket/users/123/images/<id>/small?key=backend-1&iat=1798189200&exp=1798192800&sig=…
https://my-bucket.example.com/moxyd/my-bucket/users/123/images/<id>/{variant}?for=variants&key=backend-1&iat=…&exp=…&sig=…
https://my-bucket.example.com/moxyd/my-bucket/users/123/images/<id>?for=exists&key=backend-1&iat=…&exp=…&sig=…
```

```
sig = base64url(HMAC-SHA256(signing_key("url"), text))
```

`text` has one field per line. It always has 10 lines, separated by `\n`, without one at the end:

| Line | Content | Example |
|---|---|---|
| 1 | Version and purpose | `moxyd/v1/url` |
| 2 | Bucket | `my-bucket` |
| 3 | Tenant, empty if there is none | `users` |
| 4 | Value, empty if there is none | `123` |
| 5 | `files` or `images` | `images` |
| 6 | Id, lowercase with hyphens | `01a2a995-da60-7000-8000-000000000001` |
| 7 | `_orig`, the variant as in the URL, `*` for all variants, or `?` for `for=exists` | `small.webp` |
| 8 | Key id | `backend-1` |
| 9 | `iat` | `1798189200` |
| 10 | `exp` | `1798192800` |

- **The order and the content of these lines belong to the protocol.** They name the object and do not follow the URL, so a new structure of URLs would not change any signature.
- An empty line is not left out. No field can contain a line break, a tenant or a value is never empty, and no variant can be called `_orig`, `*` or `?`, so two objects never have the same text.
- Everything before the bucket and other query parameters are not signed, so a reverse proxy can change them. A percent-encoded path is rejected.
- With `for=variants` line 7 is `*`. It covers every variant in every format, also those added to the config later, but **never `_orig`**, which can contain GPS data.
- With `for=exists` line 7 is `?`. It is accepted only by `HEAD …/<type>/<id>` and gives no access to the content. It is allowed with `read`, `read_url`, `write` or `write_many` for this place: who may upload there may ask whether an upload exists. It is not rounded, and its lifetime is limited by `max_lifetime.read_url`.
- Without `for`, `small`, `small.webp` and `_orig` need separate signatures. `/small` still chooses the format by `Accept`.
- Config still applies: a signed `_orig` returns 404 when `serve_orig` is off, and expired objects stay expired.
- If `sig` is present on a private object, only it is checked. There is no fallback to the cookie.
- Anyone who has the URL can use it until `exp`.
- Only for signed URLs, the SDK rounds `iat` down to a step, one hour by default, and sets `exp = iat + step + lifetime`. Repeated calls then return the same URL, so browsers can cache it. The URL lives at least the requested lifetime and at most one step longer. Tokens are never rounded. `max_lifetime.read_url` applies to the sum of both.

Test vectors: secret `00 01 … 1f`, bucket `my-bucket`, id `01a2a995-da60-7000-8000-000000000001`, key id and times as in the table above.

| Tenant | Value | Type | Line 7 | `sig` |
|---|---|---|---|---|
| `users` | `123` | `images` | `small` | `i7tGrZ46aymL-ODzZRizv4VpOJ-Albgyyas6-krr-sM` |
| `users` | `123` | `images` | `small.webp` | `GqCFiBq_cLBTe6yraINdFnRx60oToG8oFw9V3X-GzKY` |
| `users` | `123` | `images` | `*` | `tDjHg0OB4S3FIjIdvj5Fd0Pml6luvXPSRuztlIZiX-Q` |
| `users` | `123` | `images` | `_orig` | `lHVXCPmi_SJOXYPpq0L_ALGf_tZdrSOVhcK0Os6paZ8` |
| `public` | | `images` | `small` | `Ei8KGQ0wh9brpGe3XO2oZlqg4z9P7ZCt4wXTFFcfN5U` |
| |  | `files` | `_orig` | `bhLRYSQB7f8Gw-d3KGfpa-ViQlPBMPYeewxfaLk2Y5k` |
| `users` | `123` | `images` | `?` | `sVso4BEEmR9VIPxnEz-hbV_tIHTnPnJg9t_Fvo03H24` |
| |  | `files` | `?` | `vJD1Wdl_FrOYYtEkkpHsotbZJSLtYKqp9X8jUzjm9Co` |

### Token format

```
v1.<key id>.<issued at>.<expires at>.<payload>.<signature>

payload   = base64url(JSON), without padding
signature = base64url(HMAC-SHA256(signing_key("token"), everything before the last dot))
```

The payload is exactly one of:

```json
{"read":[["my-bucket","users","123"]]}
{"write":{"to":["my-bucket","users","123"],"type":"images","max_size":1048576,"once":"AAECAwQFBgcICQoLDA0ODw"}}
{"delete":["my-bucket","users","123"]}
```

An area is an array of a bucket, a tenant and a value, in the order of the URL:

| Area | Covers |
|---|---|
| `["my-bucket"]` | Objects without a tenant |
| `["my-bucket","*"]` | The whole bucket |
| `["my-bucket","users"]` | A tenant without a parameter. Nothing, if it has one |
| `["my-bucket","users","123"]` | One value of the tenant |
| `["my-bucket","users","*"]` | The whole tenant |

- The version comes first, and a later version may change everything after it. An unknown version is rejected before anything else is read.
- Times are unix seconds, decimal, without a sign or leading zeros.
- The proxy checks the signature over the text as it was received, and decodes the JSON only after. Spaces and the order of fields in `write` are therefore free.
- `*` is allowed only in `read`, and requires `any_param: true` for the issuer. It is not a valid name or value, so it cannot be mistaken for one.
- `type` is `files` or `images`. `max_size` is optional and above 0. It can only lower the config limit.
- `once` is 16 random bytes in base64url without padding, new for every token. It makes the token work only once, see below. Without it, the token can be used until it expires.
- Everything else makes the token invalid: an empty area or more than 3 parts, `null` or a number inside of it, `*` next to a value, invalid names, unknown, repeated or `null` fields, an empty `read` list, no action or more than one. `null` matters: a backend that sends it by mistake instead of a tenant must not get access to objects without a tenant.
- Uploads accept only `write`, deletion only `delete`, everything else only `read`.
- A delete token is accepted only from the `Authorization` header, never from a cookie or the URL.
- `token` and `sig` must be removed from access logs. Responses carry `Referrer-Policy: no-referrer`.
- The narrowest grant is one tenant parameter value. Tokens cannot name a single object, by design: access to one object is given only with a signed URL.

### Write tokens that work once

One token with `once` stores at most one object. A repeated request with the same token returns the **same answer** with 200 and stores nothing again. So a client can repeat an upload after a broken connection without creating a second object.

- **Used tokens are files** in the storage of the bucket: `<prefix>/moxyd_used/<unix day of expiry>/<name>`. The name is the SHA-256 of the token without its signature, in hex. The content is the id of the object.
- The file is written after everything but `_meta`, and only if it does not exist yet. So of several uploads at once, also through several replicas, one wins, and the others remove what they have stored and return its answer. In one process, the second upload at the same time is 503.
- The token is used up only at the end. A broken connection or a refused file does not cost it.
- 409 if the token was used, but there is no object, for example after a crash. The client needs a new token.
- It costs one read and one write in the storage per upload.
- Old days are removed by `gc`, or on S3 by a lifecycle rule for `moxyd_used/`. `export` and `list` do not see this folder.

## 7. TTL and deletion

`moxyd gc [--dry-run]` runs from cron or on an optional internal interval. It works the same on every backend and is safe to run in parallel.

1. For each tenant with a TTL, walk `aa/bb/cc/dd` and take the time from the **key**, never from the modification time.
2. When a whole window is older than the TTL, delete its objects. On the filesystem, also remove empty folders.
3. For every tenant, including `ttl: never`, scan windows from 1 to 7 days old and delete uploads that have no `_meta`.
4. On the filesystem, delete files in `moxyd_tmp` older than 24 hours. They are left by cancelled writes.
5. Delete folders of `moxyd_used` whose day is over.

A run stops with an error if it would delete more than a configured number of objects, unless forced. This protects against a mistaken TTL change.

Explicit deletion removes variants, `_orig`, then `_meta`. `_meta` goes last so that a failed deletion can be retried.

S3 lifecycle rules may replace step 2 on S3, but are not required.

## 8. Encryption

Enabled per bucket. It protects against anyone who can read the storage: the provider, a leaked S3 key, a stolen disk or backup. It does **not** protect against a compromised moxyd host, which holds the keys.

`_orig`, `_meta` and variants are encrypted. Storage keys and object sizes stay visible, including tenant names and parameters.

**File format, version 1**

```
header: magic "MOXY" (4) | version u8 | key_id u32 BE | salt (32 random bytes)
body:   chunks of 64 KiB plaintext, each followed by a 16-byte tag
```

- Cipher: ChaCha20-Poly1305.
- File key: `HKDF-SHA256(ikm = master key, salt = salt, info = "moxyd/v1/file" || version || key_id || uuid (16 bytes) || file name)`. The file name is `_orig`, `_meta` or the variant file name, so stored files cannot be swapped unnoticed.
- Nonce: 11-byte big-endian chunk counter, then one byte: `1` for the last chunk, otherwise `0`. This detects truncation and reordering. An empty file is one empty last chunk.
- Chunk `n` starts at `41 + n * 65552`. A `Range` request reads only the chunks it needs.
- A chunk is sent to the client only after its tag is verified.

**Keys**

- A lost master key means **all data is lost**. Keep a copy offline, away from both the server and the storage.
- Rotation: add a key and change `active_key`. Old files stay readable while their key is in the config. Retiring a key requires re-encrypting its files.
- moxyd refuses to start if a bucket has encryption on and no active key is available.
- **moxyd refuses to start with a wrong key.** Every storage with an encrypted bucket has a small file for each key id, `<prefix>/moxyd_keys/<id>`, which only this key can open. `moxyd serve` writes the missing ones, `moxyd config check --connect` only reads them. Without this, another key under the same id would encrypt new objects, and only opening an old one would show the mistake. A key that was replaced before the first start of a version with these files cannot be noticed.

The file has the format above, with a uuid of zeros, the file name `_key` and the content `moxyd`.

**Turning it on later** affects new objects only. A bucket with encryption on rejects unencrypted objects, unless `allow_plaintext: true` is set for a migration.

**Recovery.** `moxyd export <bucket> <dir>` decrypts everything into files named `<id>.<extension>`. It needs only the storage, the config and the keys, not a running service. `moxyd verify` reads all objects and checks tags and hashes.

## 9. Backend notes

**S3**

- Keys are time-ordered, so current uploads share a key prefix, and S3 limits request rates per prefix. One upload costs several PUTs (`_orig`, `_meta`, variants). Load-test before relying on high upload rates.
- If one stream of uploads ever outgrows this, an optional random segment before `aa` can be added for new buckets without changing existing paths. AWS guarantees 3,500 writes per second per partition, roughly 700 image uploads, so v1 does without it.
- Add a lifecycle rule that aborts incomplete multipart uploads.
- For an archive, enable bucket versioning: encryption does not protect against deletion.

**Filesystem**

- Writes must be atomic: temporary file on the same volume, then rename (`atomic_write_dir` in OpenDAL).
- Several replicas need a shared volume.
- Each upload creates several files and folders. Watch inode usage.

**Operation**

- **moxyd needs a reverse proxy for TLS, and it should buffer requests**: receive an upload completely before it passes it on. Otherwise slow clients hold memory of moxyd, and can use up `upload_memory` and `file_uploads`, which TIFF files need too. nginx does it by default (`proxy_request_buffering on`), Caddy and Traefik only if it is turned on.
- One upload of a file to S3 collects 5 MiB in memory, so `file_uploads: 32` is at most 160 MiB. A file can have up to about 48 GiB.
- Graceful shutdown (in `moxyd_proxy`): on SIGTERM, stop accepting requests, finish the current ones within a time limit, then exit.
- Logs as JSON, and OpenTelemetry logs and traces, exported over OTLP. Metrics are recorded, their export comes later. All of them are listed in the [spec of `moxyd_cli`](packages/moxyd_cli/SPEC.md), section 6. Tokens, signatures and keys never appear in them.

## 10. Plan

**v1** is the full set below. The steps are build order, not separate releases.

| Step | Scope |
|---|---|
| 1 | Config, S3 and fs, storage layout, tenants with parameters, encryption |
| 2 | Signed tokens, signed read URLs, Rust SDK (`moxyd_auth`, `moxyd_sdk`), `public` / `private` access |
| 3 | `files`: upload, type checks, read with `Range`, CORS |
| 4 | `images`: variants, JPEG, PNG and lossy WebP output, HEIC input, `Accept`, on-request generation |
| 5 | `sync` and `default_sync` |
| 6 | TTL enforced on read, `export` |
| 7 | Graceful shutdown, OpenTelemetry logs, metrics and traces |
| 8 | `cdn: revalidate`, tested with Cloudflare, CloudFront and nginx |

**v2:** `gc`, deletion, `list`, `verify`.

**Later:** `_session` for moxyd on another domain; audio and video, in a separate background worker.

Config options that are not implemented yet are rejected at startup, not ignored. In v1 expired objects return 404 but still occupy storage until `gc` ships.

**After v1, if needed:** AVIF output through `image` (pure Rust, but slow).

**Not in v1:** a gRPC token endpoint.

## 11. Crates

```
moxyd_cli -> moxyd_config -> moxyd_proxy, moxyd_core, moxyd_storage, moxyd_image, moxyd_auth, moxyd_sdk
moxyd_cli -> moxyd_proxy -> moxyd_core -> moxyd_storage, moxyd_image, moxyd_auth
moxyd_sdk -> moxyd_auth, moxyd_types
moxyd_storage, moxyd_image, moxyd_auth, moxyd_config -> moxyd_types
```

| Crate | Responsibility |
|---|---|
| `moxyd_types` | What names an object, and the rules for these names. Only what at least two crates need, no logic beyond validation |
| `moxyd_storage` | Writes, reads, deletes and encrypts objects. The only crate that knows paths |
| `moxyd_image` | Turns one image into variants, with its own queue and limits |
| `moxyd_auth` | Issues and verifies tokens and signed URLs, checks and builds object URLs. No I/O |
| `moxyd_sdk` | For Rust backends: upload URLs, cookies, checked and signed URLs. Hides how they are built. See [`packages/moxyd_sdk/SPEC.md`](packages/moxyd_sdk/SPEC.md) |
| `moxyd_config` | The config file: YAML, variables, defaults and checks. **The only place with inheritance.** Every crate declares its own config, this one fills them in. Only `moxyd_cli` uses it. See [`packages/moxyd_config/SPEC.md`](packages/moxyd_config/SPEC.md) |
| `moxyd_core` | Everything that is moxyd but not HTTP: access, upload and read flow, `_meta`, file type checks, TTL, generating variants. See [`packages/moxyd_core/SPEC.md`](packages/moxyd_core/SPEC.md) |
| `moxyd_proxy` | HTTP only: URLs, `Accept`, headers, cookies, status codes, graceful shutdown. A library. See [`packages/moxyd_proxy/SPEC.md`](packages/moxyd_proxy/SPEC.md) |
| `moxyd_cli` | The only binary, `moxyd`. Reads the config file and sets up telemetry; the other crates only use `tracing`. See [`packages/moxyd_cli/SPEC.md`](packages/moxyd_cli/SPEC.md) |
| `moxyd_gc`, v2 | Deletes expired objects and leftovers. Uses `moxyd_core` |

- `moxyd_storage`, `moxyd_image` and `moxyd_auth` do not depend on each other or on `moxyd_core`.
- There is no separate crate for `files`: files and images share almost all logic, which lives in `moxyd_core`.

Commands:

```
moxyd serve
moxyd ping
moxyd config check
moxyd config sdk
moxyd config diff
moxyd key generate
moxyd token read | write | url
moxyd export
moxyd gc | list | verify | token delete   # v2
```
