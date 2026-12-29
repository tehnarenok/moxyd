# moxyd_core specification

Everything that is moxyd, but not HTTP: who may do what, how an upload is stored, how a variant is found or made.

**The line:** "may this be done?" and "what is returned?" is decided here. "How does it look in a request or response?" is decided in `moxyd_proxy`.

| In scope | Out of scope |
|---|---|
| Access: tokens, `private` / `public`, issuer rules, TTL, `serve_orig` | Where a token is in a request: `moxyd_proxy` |
| Upload: type, limits, order of writes, `_meta` | Paths, encryption: `moxyd_storage` |
| Which variant in which format, making and storing it | Decoding and encoding: `moxyd_image` |
| Memory for images outside of `moxyd_image`, time limits | The config file, inheritance: `moxyd_config` |
| Own background tasks and their end | Export of logs, metrics and traces: `moxyd_cli` |

**Principles**

- **No way around the access check.** Every function that a client can reach takes `Credentials`. Only `objects` and `original` do not: they are for `export` of `moxyd_cli`, and `moxyd_proxy` must not call them. There is no "is it allowed?" function that somebody could forget to call.
- Whatever can be refused is refused before the storage is asked.
- No caches. Two things are shared for a short time only: running generations and the memory limit.
- `CoreConfig` is final. Nothing in it means "inherited".

## 1. API

```rust
/// Cheap to clone.
pub struct Core;

impl Core {
    pub fn new(config: CoreConfig) -> Result<Self>;
    /// Are all storages reachable, and are the encryption keys the right ones?
    pub async fn check(&self) -> Result<()>;
    /// The same for the start of a server: also remembers new keys.
    pub async fn prepare(&self) -> Result<()>;

    /// `size` is the announced one, for an early refusal.
    pub async fn upload<S>(&self, area: &UploadPath, credentials: &Credentials<'_>, size: Option<u64>, body: S) -> Result<Uploaded>
    where S: Stream<Item = Result<Bytes, BoxError>> + Send + 'static;

    /// No I/O. Everything that can be decided without the storage.
    pub fn open(&self, path: &ObjectPath, credentials: &Credentials<'_>, accepted: &[OutputFormat]) -> Result<Found>;
    pub async fn exists(&self, object: &ObjectId, credentials: &Credentials<'_>) -> Result<bool>;

    /// Without any check of access, only for commands of `moxyd_cli`.
    pub fn objects(&self, bucket: &str, tenant: Option<&str>) -> Result<BoxStream<'static, Result<ObjectId>>>;
    pub async fn original(&self, object: &ObjectId) -> Result<Original>;

    /// Refuses new work and waits for running tasks.
    pub async fn shutdown(&self, timeout: Duration);
}

/// As they were in the request, unchecked.
#[derive(Default)]
pub struct Credentials<'a> {
    pub query: &'a str,                   // may contain a signature
    pub upload_token: Option<&'a str>,    // `?token=`
    pub cookies: Vec<&'a str>,            // the proxy limits their number
}

pub struct Uploaded {
    pub object: ObjectId,
    pub content_type: &'static str,
    pub size: u64,
    pub serves_orig: bool,
    pub info: MediaInfo,
    /// The answer of an earlier upload with the same token. Nothing was stored.
    /// The body was not needed, and these are its limits for whoever drops it.
    pub repeated: Option<Unread>,
}

pub struct Unread { pub max_size: u64, pub idle_timeout: Duration }

/// What is known only for one kind of media. A new kind is a new entry here.
#[non_exhaustive]
pub enum MediaInfo {
    File,
    Image { width: u32, height: u32, variants: Vec<UploadedVariant> },
}

pub struct UploadedVariant {
    pub name: String,
    pub formats: Vec<OutputFormat>,       // in order of preference
    pub tiles: Option<TilesInfo>,         // None: one image
}

pub struct TilesInfo { pub size: u32, pub max_zoom: u32, pub width: u32, pub height: u32 }

pub struct Found;

impl Found {
    /// `None` if the format depends on the source, see section 4.
    pub fn etag(&self) -> Option<&str>;
    pub fn grant(&self) -> GrantedBy;                 // Public | SignedUrl | Token
    /// When the object or the access ends, whichever is first.
    pub fn expires_at(&self) -> Option<SystemTime>;
    /// Resolves when the headers are known. The content is the stream in `Read::body`.
    pub async fn read(self, range: impl RangeBounds<u64>) -> Result<Read>;
}

pub struct Read {
    pub etag: String,
    pub content_type: String,
    pub media: MediaType,
    pub extension: Option<&'static str>,  // for the name of a download
    pub size: u64,
    pub range: Range<u64>,
    pub body: BoxStream<'static, Result<Bytes>>,   // read from the storage while it is sent
}
```

Reading has two steps, so that a refusal and `304` cost no request to the storage:

```rust
let found = core.open(&path, &credentials, &accepted)?;
if matches(if_none_match, found.etag()) { return not_modified(&found); }
let read = found.read(range).await?;      // size, type and ETag
Body::from_stream(read.body)              // the content, never collected in memory
```

The time comes from a clock inside of `Core` that tests can set. The feature `internals`, off by default, gives other crates and `tests/` the same access: the clock, and a storage that can be watched, slowed down and broken.

## 2. Config

Every type is declared in the crate that uses it. `CoreConfig` only puts them together, and declares what no other crate needs: tenants, TTL, the rules for files, and the variants. `moxyd_image` only transforms, it does not know which outputs belong to a variant. It is filled in by [`moxyd_config`](../moxyd_config/SPEC.md), which also handles inheritance and defaults.

```rust
pub struct CoreConfig {
    pub storage: StorageConfig,           // moxyd_storage
    pub image_limits: Limits,             // moxyd_image
    pub issuers: Vec<Issuer>,             // moxyd_auth
    pub limits: CoreLimits,
    pub buckets: HashMap<String, Bucket>,
}

pub struct CoreLimits {
    /// Encoded images in memory while they are uploaded.
    pub upload_memory: u64,               // 256MiB
    /// Encoded originals in memory that are read for variants.
    pub source_memory: u64,               // 256MiB
    /// Uploads of files at once, and of TIFF.
    pub file_uploads: usize,              // 32
    /// Longest wait of a request for a missing variant.
    pub variant_wait: Duration,           // 50s
    /// Missing variants that wait at once.
    pub max_waiting_variants: usize,      // 1000
    /// Longest pause between two parts of an upload.
    pub upload_idle_timeout: Duration,    // 30s
    /// Longest upload of an image, because it is held in memory. Files have none.
    pub image_upload_timeout: Duration,   // 5m
    /// Longest read or write of one image file. Then its memory is given back.
    /// One second more for every MiB, so that large files have a chance.
    pub image_storage_timeout: Duration,  // 60s
}

pub struct Bucket {
    pub require_tenant: bool,
    pub files: Option<Files>,             // None: disabled
    pub images: Option<Images>,           // None: disabled
    pub no_tenant: Access,                // for objects without a tenant
    pub tenants: HashMap<String, Tenant>,
}

pub struct Tenant {
    pub parameter: Option<Parameter>,
    pub access: Access,
}

/// From `moxyd_types`, because `moxyd_sdk` needs the same rule. The pattern always
/// matches the whole value.
pub use moxyd_types::Parameter;

pub struct Access {
    pub visibility: Visibility,           // Private | Public
    pub ttl: Option<Duration>,            // None: never expires
    pub serve_orig: bool,                 // images only
}

pub struct Files {
    pub max_size: u64,
    pub allow: Option<Vec<String>>,       // None: every type
    pub unknown: Unknown,                 // Deny | Allow
}

pub struct Images {
    pub max_size: SourceLimit,            // one value for every source format
    pub max_pixels: SourceLimit,
    pub variants: HashMap<String, Variant>,
}

pub struct Variant {
    pub mode: Mode,                       // Sync | DefaultSync | Lazy
    /// For every source format, in order of preference. Never empty.
    pub outputs: HashMap<SourceFormat, Vec<Output>>,   // moxyd_image::Output
}
```

`Core::new` creates `Storage`, `ImageProcessor` and `Verifier`, whose constructors check their parts, and rejects names in `files.allow` that it cannot detect. Tests build a `CoreConfig` directly.

## 3. Access

The same order for `open`, `exists` and `upload`:

1. The bucket exists, and `files` or `images` is enabled in it. Otherwise `NotFound`.
2. The tenant exists, has a value exactly if it has a parameter, and the value matches the pattern. Otherwise `NotFound`. An upload without a tenant while `require_tenant` is on is `BadRequest`.
3. The credentials, see below. `Unauthorized` or `Forbidden`.
4. Only for objects: not expired (creation time from the UUIDv7 + `ttl`), and `serve_orig` for the original of an image. Otherwise `NotFound`.
5. The variant exists in the config, and an explicit format is one of its formats. Otherwise `NotFound`.

**Which credentials count**

| Operation | Public | Private |
|---|---|---|
| `open` | None needed, none checked | A signature in `query`. If there is none: `cookies` |
| `exists` | None needed | A signature with `for=exists` in `query`. If there is none: `cookies` |
| `upload` | `upload_token` always, also in a public bucket | The same |

- If there is a signature, only it is checked. There is no fallback to the cookies. A signature for the content is `Unauthorized` for `exists`, and the other way round.
- Of several cookies, one that covers the request is enough. If none does: `Forbidden` if at least one is valid, otherwise `Unauthorized`.
- `Unauthorized` holds the reason from `moxyd_auth` for the log. The client never sees it.

## 4. Reading

### Which format

A variant without an explicit format gets the first of its formats that is in `accepted`, otherwise the last one. The list of formats depends on the format of the **uploaded** image: PNG can become `[webp, png]`, everything else `[webp, jpeg]`. The config has the lists, but only `_meta` knows which one applies to this image.

- Make the choice for **every** source format. If all give the same result, it is known without the storage. With browsers that accept WebP this is the normal case, and `_meta` is not needed.
- If not, `etag()` is `None`, and `read` loads `_meta` first.

**Formats that do not fit are skipped,** as if they were not in the list. `ImageProcessor::fits` decides: WebP cannot hold more than 16383 pixels per side, and a full-size WebP of a 48-megapixel photo needs more than the default `max_job_memory`, while JPEG does not. The same list is used everywhere: for what is made at the upload, for the formats in its response, and for reading. So a client is never promised a format that it cannot get. If not even decoding the image fits, no format does: the response of the upload has no variants, and every request for one is `NotFound`.

### Variant

1. Read its file. If it is there, that was all: **no `_meta`, one request to S3**.
2. If not, load `_meta`, once per variant and only before generating it. It says whether the object exists (otherwise `NotFound`), the source format, the dimensions, `alpha` and `decode_memory`. So a format that is wrong or does not fit is found without reading the original.
3. An explicit format that is not in the list for this source is `NotFound`. If the chosen format does not fit, the choice is made again without it, and step 1 is repeated with the new one. If the format was explicit, or none fits: `NotFound`. An image above `max_pixels`, because the limit was lowered after its upload, is `TooLarge`, also without reading the original.
4. Generate it, section 6.

### Tile

`zoom@2_1_0.webp` is a tile of the variant `zoom` (root spec, section 5). `Variant` above applies to the file that has all tiles, except for reading it:

1. If the file is being made or was just made, take the tile from memory. Whoever comes first starts the work, all others wait for it.
2. Read the first 64 KiB of the file. They have the index; only above 16 000 tiles the rest of it is one more request. If the tile is in this part too, that was all.
3. Find the tile in the index and read its bytes, from the same version of the file. If it was replaced in between, by another process that made the same tiles, start again with the index, up to 3 attempts in total.

So a tile takes two requests to S3, one after the other, and one if it belongs to the small levels at the start. Indexes are not kept in memory: there are no caches. A tile outside of the image is `NotFound`. A damaged index is a `Storage` error.

`zoom.json` describes the tiles. It needs only `_meta`, makes nothing, and is `NotFound` for a variant without tiles or if no format fits.

### Another format than expected

The result can have another format than `Found` expected. `Read::etag` is always right, so the proxy compares it once more.

### Original

`_orig` and `_meta` are read in parallel: `_meta` has the content type. Ranges are supported only here.

### Without credentials

`Core::original` loads `_meta`, also of an expired object. `Original` tells the size and the extension, and its `read` compares size and SHA-256 with `_meta`. They are known only at the end, so the stream then ends with an error if they differ.

### ETag

```
etag = base64url(first 16 bytes of SHA-256("<uuid>/<file name>"))
```

For a tile, `/<z>_<x>_<y>` is added to the name of its file.

The one of `zoom.json` is made of its content, so it needs `_meta`, also for a 304. That is one small request each time a viewer opens.

It is a hash of the name, not of the content, so it needs no storage. A file name includes the fingerprint of all settings, and originals never change, so it is still a strong ETag. Because of the hash, clients do not see how files are named and cannot rely on it.

## 5. Upload

`UploadPath` is bucket, tenant and media type. The id is made here, **the only place that creates UUIDs**, after the access check.

### Tokens that work once

A token with `once` stores at most one object (root spec, section 6). Which ones were used is in the storage, see `Storage::use_token`.

1. After the access check, claim the token in a set in memory. If an upload with it is running in this process: `Busy`.
2. If the token was used before, read `_meta` of the object that used it, and return the same answer with `repeated`. The body is not read. Variants are listed with the current config.
3. Upload as below, up to `_meta`.
4. Mark the token as used by this object. **Only one can win**, also with several processes. Who is too late removes the own object and returns the answer of the winner, as in step 2.
5. Write `_meta`.

- The token is used only at the end, so a broken connection or a refused file does not cost it.
- `AlreadyUsed` if the token is marked, but there is no answer: after a crash between steps 4 and 5, if `_meta` could not be written, or if the marking itself was interrupted. The client needs a new token. Before that, step 2 looks again for one second, because another process may be between these two steps.
- S3 can say "exists already" to the one who has won, if the first answer was lost and the request was repeated. So the content of the file decides, not the answer.

### Files

At most `file_uploads` at once, because each holds one part for S3 in memory. This is checked before the body is read, more are `Busy`.

1. Collect the first bytes, at most 8 KiB, and detect the type. Check `allow` and `unknown`.
2. Stream into `_orig`. Count the size and compute SHA-256 on the way. Above the limit (the smaller of `files.max_size` and `max_size` of the token) the stream fails, and `moxyd_storage` leaves nothing behind.
3. Mark the token as used, and write `_meta`. If that fails, delete the object.

### Images

Images are at most a few megabytes and are needed as a whole, so they are collected in memory. A bad image is refused before anything is stored.

1. Collect the body within the memory limit of section 7. The same limits of size.
2. Detect the format. Only the formats of `moxyd_image`; the size from `probe` must be within `max_pixels`.
3. Process the outputs of variants with `sync` (all formats that fit) and `default_sync` (the first one that fits), in **one** job.
4. Write `_orig` and the results in parallel. Then mark the token as used, and write `_meta`. Each result is written as soon as it is ready, and no write takes longer than `image_storage_timeout`.
5. If `_orig` or `_meta` fails, delete the object, and the upload fails. If a variant fails, only log it: it is made at the first request.

What a failure in step 3 means:

| Error of `moxyd_image` | Upload |
|---|---|
| `InvalidImage`, `UnsupportedFormat` | Refused, nothing is stored |
| `TooLarge`, `Busy`, `Encode` | Goes on without the outputs that failed. If the whole job failed, without all of them |

- A large photo is therefore always kept, and one heavy variant does not stop the small ones.
- Outputs that fit alone but not together: `moxyd_image` leaves out the heaviest. They are made at the first request.
- Outputs that failed with `Busy` go into the line of section 6 after the upload. They read the original from the storage again, so nothing is held while they wait. Otherwise 30 uploads at once would leave most previews to the first visitor.
- If all variants are `lazy`, only the header was read. A damaged image is then noticed at the first request of a variant.

### TIFF

A scan can have hundreds of megabytes. So it is not collected, but stored first and checked then:

1. Read the first bytes. If it is a TIFF, take one of `file_uploads`, as for a file. If none is free: `Busy`.
2. Stream it into `_orig`. Count the size and compute SHA-256.
3. Read the description of the image back from the storage, in parts of 64 KiB. It is often at the end of the file, so it cannot be read on the way.
4. Check format and `max_pixels`. If anything is wrong, delete the object.
5. Mark the token as used, and write `_meta`.

- Nobody sees an object before step 5, because it exists only with `_meta`.
- **Variants with `sync` and `default_sync` are made right after the answer.** They go into the line of section 6 and read the original from the storage. Who asks for one earlier waits for it. So damaged pixels are not noticed at the upload. Every request for a variant of such an image then reads the original again, until the object is deleted: failures are not remembered.
- `upload_memory` and `image_upload_timeout` do not apply, because nothing is held in memory. `upload_idle_timeout` does.
- All TIFF files take this way, also small ones, so that there is only one.

### Both

- `_meta` is always last: an object exists only if it has one.
- An upload is a task of `Core` that reads the body. If the client goes away before the last byte, the body fails and nothing is stored. If it goes away later, the upload is finished.
- What a crash leaves behind (`_orig` without `_meta`) is removed by `gc`.
- The name that the file had on the user's device is not stored. A backend that needs it keeps it next to the id.

### Types

A table in this crate: name for the config, MIME type, extension, signature. Images use `moxyd_image::detect`. Everything else comes from `infer`, limited to the types of the table, so that an update cannot change what is allowed. The old `doc`, `xls` and `ppt` are missing: their first bytes do not tell them apart. For `docx`, `xlsx` and `pptx` this crate looks at the names in the archive itself, because `infer` finds them only in the usual order. Text, such as HTML, has no signature and counts as unknown. Unknown content is `application/octet-stream`. The `Content-Type` of the client is ignored.

## 6. Generating a variant

1. **One generation for all.** A map from object and file name to the running task. Whoever finds an entry waits for the same result. Loading `_meta` is a part of the task, unless the request already has it.
2. **Wait in the line,** see below.
3. Look for the file once more. A slow answer that there is none can be older than the end of another generation, and then all the work would be done twice.
4. Take memory for the whole original, section 7, and read `_orig` completely.
5. `ImageProcessor::process_at` with this one output.
6. Give the encoded bytes to everyone who waits, and let them go on first: encrypting a large file does not pause. Then write it to the storage, for at most `image_storage_timeout`. Nobody waits for the write, and if it fails, it is only logged.
7. Remove the entry from the map after the write, so that a request in between does not start again.

**The line.** A page with 60 new images asks for all of them at once, and browsers do not repeat an `<img>` after a 503.

- Who waits in the line holds nothing: no memory, no original, no place in the queue of `moxyd_image`. So it cannot block anything, and may be long: `max_waiting_variants`. Beyond that it is `Busy` at once.
- First come, first served: a turn, then a place in the queue of `moxyd_image` (`ImageProcessor::place`), then memory. There are `max_jobs + 1` turns, so the next original is already read while an image is processed.
- **One file with tiles at a time.** Cutting them can take minutes, and a few scans would take all turns and all memory. The others wait before they get a turn.
- **One very large original at a time,** which is one that needs more than half of `source_memory`. A second one would wait there for the first, and every small original behind it too. Only until it is decoded.
- The order is always tiles, large original, turn, so nobody can wait in a circle.
- If `moxyd_image` is `Busy` all the same, because uploads took its memory, the generation waits again, up to 5 attempts in total.
- A request waits at most `variant_wait`, then it is `Busy`. The generation itself goes on.

**Rules**

- It is a task of `Core` and **goes on if all clients go away**: the work is almost done, and the next request needs it.
- An error goes to all who wait. It is not remembered, the next request tries again.
- The result keeps its part of the memory of `moxyd_image` until the last copy of its bytes is dropped: by the write and by the slowest client. Both have a time limit, the second one in `moxyd_proxy`.
- A task handles one image. It never starts a second one while it holds results.

## 7. Memory

| What | Limit |
|---|---|
| Decoded pixels and encoded results | `image_processing.max_memory`, in `moxyd_image` |
| Images being uploaded | `upload_memory` |
| Originals read for variants | `source_memory` |
| Files and TIFF being uploaded | `file_uploads` × one part of a multipart upload (5 MiB), in `moxyd_storage` |

- Two limits for images, so that uploads can never stop anyone from reading: 13 clients that announce 20 MiB each and then send nothing take all of `upload_memory`.
- Both are semaphores. The permit is attached to the bytes and is returned when the last copy is dropped, never earlier, as in `moxyd_image`.
- If the size is known (`Content-Length`, or the size of `_orig`), all of it is taken at once. Otherwise it grows with the data, in steps of 256 KiB, or by what is left if that is enough for the data at hand.
- **No upload waits for it.** If it is not enough, the upload fails with `Busy`. Many uploads that wait for each other while holding a part could never finish.
- A generation waits, because it takes the memory of the whole original at once and holds none before.
- `source_memory` must be at least the largest `images.max_size`, and `upload_memory` the largest one except TIFF. Otherwise such an image could never be read or uploaded. `Core::new` checks this.

## 8. `_meta`

JSON, encrypted like every other file if the bucket is:

```json
{
  "version": 1,
  "bucket": "my-bucket", "tenant": "users", "value": "123",
  "type": "images",
  "image": { "width": 4284, "height": 5712, "alpha": false, "decode_memory": 171291456 },
  "content_type": "image/heic",
  "size": 2417733,
  "sha256": "9f86d081…"
}
```

- `tenant` and `value` are absent if there is nothing to say.
- `image` is required if `type` is `images`. For `files` it is ignored, like every unknown field. Another kind of media gets a `type` and a field of its own, whose name must not be that of another field here.
- Dimensions are after EXIF orientation. `alpha` and `decode_memory` (section 4 of `moxyd_image`) are properties of the image, not decisions, so they stay right when limits in the config change. `decode_memory` is an estimate of the moxyd that stored the image: after a change of a decoder it can be off for old images, which then costs a `TooLarge` or a missing format, never memory.
- Written once, never changed. Unknown fields are ignored when reading, so a newer moxyd can add some. An unknown `version` is an error.
- If bucket, tenant, value or type do not match the path, the object is `NotFound`, and an error is logged: somebody has moved files.

## 9. Errors

| Error | Meaning |
|---|---|
| `InvalidConfig` | `Core::new` |
| `BadRequest(reason)` | For example no tenant while `require_tenant` is on |
| `Unauthorized(reason)` | No, invalid or expired credentials |
| `Forbidden` | Valid, but not for this |
| `NotFound` | Unknown, expired or missing. Never says which |
| `TooLarge` | Size or pixels above the limit |
| `TypeNotAllowed` | Type is not in `allow`, or not an image. Also content that `moxyd_storage` reserves |
| `InvalidImage` | Cannot be decoded |
| `AlreadyUsed` | The write token was used, and there is no answer to repeat |
| `RangeNotSatisfiable { size }` | From `moxyd_storage` |
| `Timeout` | The client was too slow |
| `Input` | The body of the client failed, usually because it went away |
| `Busy` | Memory or the image queue is full, an upload with the same token is running, or `shutdown` was called |
| `Encode(source)` | An image could not be encoded |
| `Storage(source)` | The storage failed, or a file is damaged |

`Storage` and `Encode` are logged here with their source, because the client gets no details. Nothing else is logged as an error: refusals are normal. `Busy` because of a limit is a `warn` that names the setting.

## 10. Shutdown

`shutdown` refuses new uploads and generations with `Busy`, also those that wait in the line, waits for running tasks up to `timeout`, and logs how many were stopped. Reads of existing files are not tasks and are the responsibility of the proxy.

## 11. Changes in other crates

| Crate | Change | Why |
|---|---|---|
| `moxyd_auth` | `UploadPath { bucket, tenant, media }` and `Urls::build_upload`; for an object without a name `ObjectPath::parse_unnamed` and `Urls::build_unnamed` | One parser for all paths. The SDK builds upload URLs from it |
| `moxyd_image` | `ImageProcessor::fits`, `ImageInfo::alpha` and `decode_memory`, and outputs that are too large fail on their own, section 4 of its spec | One heavy variant must not stop the others |
| `moxyd_config` | Section `limits` of the config file, `CoreConfig` | New options |

## 12. Structure

```
src/
  lib.rs       Core
  access/      section 3
  clock/       the current time
  config/      CoreConfig and its types
  error/
  generate/    section 6: running tasks, waiting
  memory/      upload_memory and source_memory, bytes with a permit
  meta/        section 8
  original/    reading without credentials, for `export`
  read/        Found, Read, ETag, choice of the format
  store/       moxyd_storage with our errors, log and time limit
  tasks/       uploads and generations that outlive a client
  types/       table of file types
  upload/      files, images, tokens that work once
  tests/       section 13
tests/
  memory.rs       slow storage, with a counting allocator
  memory_tiff.rs  a TIFF that is larger than all memory it may take
```

## 13. Tests

With a filesystem storage in a temporary folder, a storage that can be made slow or broken, and a clock that can be set.

- **Access:** a table of every operation × public / private × no, wrong, expired, foreign and valid credentials of every kind. Several cookies. The order of section 3, for example an expired object of another user is `Forbidden`, not `NotFound`.
- **TTL:** the last valid second; a changed TTL applies to old objects.
- **No storage access** for refusals and for `open`: a storage that fails on every call.
- **Requests:** a stored variant needs no `_meta`; counted.
- **Formats:** the table of source formats × `accepted` × lists; `etag()` is `None` exactly when the choice depends on the source; WebP above 16383 pixels.
- **A heavy variant:** `small` and a full-size `full` with `[webp, jpeg]`, both `sync`, and a low `max_job_memory` that only JPEG fits. The upload stores `small` and `full.jpeg`, and its response lists no `webp` for `full`. `full` with `Accept: image/webp` returns the stored JPEG without reading `_orig`; `full.webp` is `NotFound`. With a higher limit after a restart, the same object is served as WebP.
- **Upload:** limits to the byte, with and without an announced size; a lower limit in the token; types; a client that goes away before and after the last byte; a failure of each write; nothing or everything is left.
- **Tiles:** the numbers of requests of section 4, with and without encryption; a file that is replaced in between; a damaged one; 60 requests for tiles of an image without tiles make them once; tiles outside of the image; `zoom` without a tile; `zoom.json`.
- **The line:** an ordinary variant is ready while several images with tiles wait, and before the second of two very large originals. `shutdown` ends all of these waits. The answer comes before the write begins.
- **TIFF:** too large, damaged or not supported leaves nothing; every write that fails; a connection that breaks; a token that works once; variants after the answer. The memory does not grow with the size of the file.
- **Tokens that work once:** repeated after success, by another process too, without reading the body or writing anything; after a broken connection, a failed write and a lost answer; 20 uploads at once and two processes leave one object; a crash between using the token and `_meta`. A token without `once` stores something every time.
- **One generation:** 100 requests at once decode once. All of them go away: the variant is stored. An error reaches all, and the next request tries again.
- **The line:** 60 requests for 60 missing variants with a small queue are all answered. 30 uploads at once: a moment later all variants are stored. More than `max_waiting_variants`, and longer than `variant_wait`, are `Busy`.
- **Uploads do not block reading:** uploads that announce all of `upload_memory` and send nothing, and a missing variant in another bucket.
- **Slow storage:** writes take 10 seconds, many uploads at once. Memory stays below the limits, the rest gets `Busy`, and everything works again afterwards. Measured with a counting allocator, as in `moxyd_image`.
- **Shutdown:** waits for a running generation, refuses a new one, stops at the timeout.
- **`_meta`:** a stored sample must always be readable; one of another object is refused.

## 14. Later

- `gc`, `list` and `verify` in v2. Like `export`, they take no `Credentials`: only `moxyd_cli` calls them.
- Deleting one object over HTTP, v2.
