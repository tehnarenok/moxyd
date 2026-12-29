# moxyd_storage specification

The only crate that talks to storage. It writes, reads and deletes objects, and encrypts and decrypts them as streams.

Callers describe **what** they want with an `ObjectKey`. Paths, file names, encryption headers and OpenDAL types never leave this crate.

| In scope | Out of scope |
|---|---|
| Building and validating paths | HTTP, tokens, access rules |
| Streaming write and read, byte ranges | Generating UUIDs (the proxy does it) |
| Encryption and key selection | Content of `Meta`, type detection, hashing, size limits |
| Deleting an object, listing for commands | Listing for clients, TTL and `gc` (later) |
| S3 and filesystem backends | Image processing, variant fingerprints |

The layout and the encrypted file format are defined in the root [`SPEC.md`](../../SPEC.md), sections 3 and 8.

## 1. Input types

`ObjectId`, `Tenant` and `MediaType` come from `moxyd_types`, together with the rules for names, values, variants and ids. `moxyd_auth` uses the same ones, so a URL and a path are always valid for both. The types are re-exported here.

```rust
/// One upload.
pub struct ObjectId {
    pub bucket: String,
    pub tenant: Option<Tenant>,   // None -> `_default`
    pub media: MediaType,
    pub id: Uuid,                 // UUIDv7
}

pub struct Tenant {
    pub name: String,
    pub value: Option<String>,    // None -> `_`, tenant without a parameter
}

pub enum MediaType { 
    Files, // -> '_files'
    Images  // -> '_images'
}

/// One stored file of an upload.
pub struct ObjectKey {
    pub object: ObjectId,
    pub part: Part,
}

pub enum Part {
    Orig, // -> '_orig'
    Meta, // -> '_meta'
    Variant(String),              // e.g. "small_1f9c03ab.webp"
}
```

The variant name is opaque here. The caller builds it from the variant, fingerprint and format.

## 2. Path

```
<prefix>/moxyd_data/<bucket>/<tenant>/<media>/<aa>/<bb>/<cc>/<dd>/<uuid7>/<value>/<part>
```

| Segment | Value |
|---|---|
| `prefix` | From the storage config, optional |
| `tenant` | Tenant name or `_default` |
| `media` | `_files` or `_images` |
| `aa/bb/cc/dd` | First four bytes of the UUID, lowercase hex |
| `uuid7` | Full UUID, lowercase, with hyphens |
| `value` | Tenant value or `_` |
| `part` | `_orig`, `_meta` or the variant name as given. Variants start with a letter, so they cannot clash with the other two |

**Validation** happens before any storage call. Failure returns `InvalidKey`.

| Field | Rule |
|---|---|
| `bucket`, tenant `name` | `[a-z][a-z0-9_-]*`, up to 64 bytes |
| tenant `value` | `[A-Za-z0-9._-]+`, up to 128 bytes, not `.`, `..` or `_` |
| variant | `[a-z][a-z0-9_-]*\.[a-z0-9]+`, up to 200 bytes |
| `id` | UUID version 7 |

Whether a tenant exists in config, and whether it needs a value, is checked by the caller.

## 3. API

```rust
impl Storage {
    pub fn new(config: StorageConfig) -> Result<Self>;

    /// Fails if a storage cannot be reached, or if a key is not the right one.
    /// Writes nothing.
    pub async fn check(&self) -> Result<()>;
    /// The same for the start of a server: also remembers new keys.
    pub async fn prepare(&self) -> Result<()>;

    /// Returns the plaintext size.
    pub async fn write<S>(&self, key: &ObjectKey, body: S) -> Result<u64>
    where
        S: Stream<Item = Result<Bytes, BoxError>> + Send;

    /// `..` reads everything.
    pub async fn read(&self, key: &ObjectKey, range: impl RangeBounds<u64>) -> Result<ReadObject>;

    /// Another part of a file that `read` has opened, with one request. `Replaced`
    /// if it is not the same file any more.
    pub async fn read_part(&self, file: &FileVersion, range: impl RangeBounds<u64>) -> Result<ReadObject>;

    /// Which object has used a write token that works once.
    pub async fn token_use(&self, bucket: &str, token: &TokenName) -> Result<TokenUse>;
    /// Marks it as used by this object. `false` if it was used before.
    pub async fn use_token(&self, object: &ObjectId, token: &TokenName) -> Result<bool>;

    /// Deletes the whole upload with all its parts.
    pub async fn delete(&self, object: &ObjectId) -> Result<()>;

    /// Every object of a bucket, or of one tenant in it.
    pub fn objects(&self, bucket: &str, tenant: Option<&str>) -> Result<BoxStream<'static, Result<ObjectId>>>;
}

pub struct TokenName { pub day: u64, pub hash: [u8; 32] }   // unix day of expiry, SHA-256

pub enum TokenUse { Unused, Unknown, By(Uuid) }

pub struct ReadObject {
    pub size: u64,                // full plaintext size
    pub range: Range<u64>,        // what `body` contains
    pub file: FileVersion,        // for `read_part`: size, version, header of the encryption
    pub body: BoxStream<'static, Result<Bytes>>,
}
```

`Storage` is cheap to clone and safe to share between tasks. All sizes and offsets are plaintext; callers never see encrypted ones.

### check

- Lists one entry under the prefix of every configured storage. It finds a wrong S3 bucket, which `read` reports only as `NotFound`.
- For every storage with an encrypted bucket and every key in the config: opens `<prefix>/moxyd_keys/<id>`, see the root spec, section 8. If the key does not fit: `WrongEncryptionKey`.
- **`prepare`** also writes these files if they are missing. **Only if they do not exist yet**, so several replicas can start at once: the file is read again after writing, and who was slower checks its key against the one of the winner.
- An incomplete file means that another process is writing it, or crashed while it did. Both look at it again for a second. After that `prepare` replaces it, and `check` treats it like a missing one.
- Takes at most 15 seconds, including retries.

### write

- The body is streamed. Memory use per write is bounded by the backend part size, not by the file size.
- The file becomes visible only when complete. If `body` yields an error, the write is aborted and nothing is left visible. Callers enforce size limits this way.
- Writing an existing key replaces it. This is safe for variants, where replicas may generate the same one. `Orig` and `Meta` must be written once; the crate does not enforce it.
- Parts are independent. The caller writes `Meta` last and calls `delete` if an upload fails halfway.

### read

- The range is clamped to the size. A start at or beyond the end returns `RangeNotSatisfiable`, except for a full read of an empty file.
- The first chunk is decrypted before `read` returns. A missing file, unknown key or damaged start is therefore an ordinary error, not a broken stream.
- **On S3 a whole file takes one request.** The answer to `GET` already has the size and the version (`ETag`), so nothing is asked before. So does a range that starts at 0; if the file is shorter, it is read to its end. Any other range takes a `HEAD` first, because what to fetch of an encrypted file depends on its size. The filesystem always asks first, it costs nothing there.
- If this one request fails, or its answer does not start within 5 seconds, the read goes on with `HEAD` and the usual attempts. If the connection breaks later, only the rest is requested, with `If-Match`: two versions of a file are never put together. The repeated requests of OpenDAL cannot do this, because they do not know the version of the first answer.
- If the file is replaced before the first chunk is decrypted, the read starts over, up to 3 attempts in total. S3 reports a replaced file itself through `If-Match`. On a filesystem it looks like `Corrupted`, so the size and modification time are compared again before that error is returned.
- Damage found later is an error inside `body`. The HTTP response has already started, so the caller must drop the connection rather than end it normally.

- **`read_part`** needs no `HEAD` and not the header again, because `FileVersion` has them. It asks with `If-Match`, so both parts are always from the same file. If it was replaced in between: `Replaced`, and the caller starts again.

### delete

- Removes every file of the object, including variants of old configs. This lists the object's own folder internally.
- `_meta` is removed last, so an interrupted deletion can be repeated.
- Deleting a missing object succeeds.
- On the filesystem, also removes the empty `<value>` and `<uuid7>` folders. It leaves `aa/bb/cc/dd` in place, because a parallel upload may be using them.

### objects

- An object is what has a `_meta`. An unfinished upload is not listed, and neither is a file at any other path.
- Tenants need not be in the config, so objects of a renamed one are found too.
- On the filesystem, a folder that cannot be read is an error in the stream, and the other folders follow. On S3 the first error is the end.
- A stream, so the size of the bucket does not matter for memory. In no particular order.
- A missing S3 bucket can look like an empty one, so call `check` before.

### token_use, use_token

- A used token is the file `<prefix>/moxyd_used/<unix day of expiry>/<SHA-256 in hex>` in the storage of the bucket. Its content is the id of the object, not encrypted: ids are in the paths anyway.
- `Unknown` is a file without a valid id: the token is used, but nobody knows by what.
- `objects` does not see these files. Days that are over can be removed: later by `gc`, on S3 also by a lifecycle rule for `moxyd_used/`.

### Files that must not exist yet

Used for `moxyd_keys` and for used tokens. Of several writes at once, also from other processes, only one may win. On S3 this is `If-None-Match: *`. **On the filesystem these files are written without `atomic_write_dir`:** the final rename would replace a file that is there, and with 50 attempts at once up to all 50 had won. The price is that a file is empty for a moment, and stays so after a crash. Every reader has to expect that.

## 4. Encryption

Enabled per bucket. Callers do not see a difference.

```
plaintext stream -> 64 KiB chunks -> ChaCha20-Poly1305 -> header + chunks -> OpenDAL
```

**Write.** Each file gets a fresh random salt, so each has its own key. The last chunk is marked in its nonce, so the writer holds back one full chunk until it knows whether more data follows.

**Read.** For a plaintext range `[start, end)`:

```
first = start / 65536
last  = (end - 1) / 65536
encrypted bytes = [41 + first * 65552, min(41 + (last + 1) * 65552, encrypted_size))
```

- The header is always needed. When `first > 0` it is a separate small request that can run in parallel with the main one.
- Plaintext size is computed from the encrypted size: `n = ceil((encrypted_size - 41) / 65552)`, `size = encrypted_size - 41 - 16 * n`. Impossible sizes return `Corrupted`.
- Whether a chunk is the last one follows from the size, so a truncated file fails on its last chunk. A range that does not include the last chunk cannot detect truncation.
- When a read takes several requests, they are pinned to one version with `If-Match` where the backend supports it.

**Mixed buckets.** Files are recognised by the `MOXY` magic.

| Bucket | File has the header | File has no header |
|---|---|---|
| `encryption: true` | Decrypt | `UnexpectedPlaintext`, or read as is with `allow_plaintext: true` |
| `encryption: false` | Decrypt, so turning encryption off keeps old files readable | Read as is |

To keep this unambiguous, an unencrypted write whose content starts with `MOXY` is rejected with `ReservedContent`.

Master and file keys are wiped from memory on drop and never appear in `Debug` output, errors or logs.

## 5. Config

The crate receives a typed config. Loading files and expanding environment variables happens elsewhere.

```rust
pub struct StorageConfig {
    pub storages: HashMap<String, BackendConfig>,   // S3 or Fs, each with an optional prefix
    pub encryption: Option<EncryptionConfig>,       // active key id and all keys
    pub buckets: HashMap<String, BucketConfig>,
}

pub struct BucketConfig {
    pub storage: String,
    pub encryption: bool,
    pub allow_plaintext: bool,
}
```

`Storage::new` fails if a bucket refers to an unknown storage, a key is not 32 bytes, key ids repeat, or a bucket has encryption on without an active key. It also rejects invalid bucket names and storage prefixes. All of these return `InvalidConfig`.

`moxyd_config` fills it in. `BackendConfig` and `EncryptionConfig` are read from the file as they are and reject unknown fields.

**Backends**

- **S3**: `region` is optional, `us-east-1` by default. AWS environment variables and profiles are ignored: only the config decides where data goes.
- **S3**: requests have a time limit per attempt, with up to 4 attempts: 10 seconds for `stat`, 60 seconds for any other call. A silent server fails a read after about 55 seconds, always less than 60, and a write after about 4 minutes.
- **S3**: multipart upload with 5 MiB parts, the smallest that S3 allows, because every write holds one in memory. A file can have up to about 48 GiB. If a write is cancelled rather than failed, for example because the client disconnected, an incomplete multipart upload may remain. A bucket lifecycle rule must clean these up.
- **Filesystem**: the root folder must exist and its path must be valid UTF-8. It is never created, so that a typo or a disk that is not mounted stops startup.
- **Filesystem**: objects are always written with `atomic_write_dir` set to `moxyd_tmp` inside the storage root, so it is on the same volume. Cancelled writes may leave temporary files there; `gc` removes them.
- Transient errors are retried by OpenDAL's retry layer. Each time there is a `warn` with the name of the storage.

## 6. Errors

| Error | Meaning |
|---|---|
| `InvalidConfig` | `Storage::new` got an invalid config |
| `WrongEncryptionKey { storage, key_id }` | `check`: this storage was used with another key under this id |
| `Unavailable { storage }` | `check` could not reach this storage |
| `InvalidKey` | A field of the key failed validation |
| `UnknownBucket` | Bucket is not in the config |
| `NotFound` | No such file |
| `RangeNotSatisfiable { size }` | Range starts beyond the end |
| `Replaced` | `read_part`: the file is another one by now |
| `Corrupted` | Bad header, impossible size or failed tag |
| `UnsupportedVersion { version }` | Written by a newer moxyd, or the version byte is damaged |
| `UnknownEncryptionKey { key_id }` | File uses a key missing from the config |
| `UnexpectedPlaintext` | Unencrypted file in an encrypted bucket |
| `ReservedContent` | Unencrypted content starts with `MOXY` |
| `Body` | The caller's input stream failed |
| `Backend` | Any other storage error |

When a file is read, a wrong master key under a known id cannot be told apart from damage and is reported as `Corrupted`. `check` finds it before.

## 7. Tests

- **Paths:** exact expected strings for each combination of tenant, value, media type and part; every validation rule.
- **Round trip**, encrypted and not, at sizes 0, 1, 65535, 65536, 65537 and several MiB, with input split at random points.
- **Ranges:** random ranges compared with a slice of the plaintext, including chunk boundaries.
- **Tampering:** a flipped byte in the header, a chunk and a tag; truncation, also exactly at a chunk boundary; swapped chunks; a file moved to another part or UUID. All must fail.
- **Format stability:** a stored encrypted sample with a fixed key must always decrypt.
- **Failed input stream:** nothing is visible afterwards.
- **Wrong storage:** a missing root folder is rejected and not created; `check` fails for an unknown S3 bucket; a server that never answers gives an error in time.
- **Wrong key:** another key under the same id, a new id, a storage from before there were such files, many starts at once with the same and with different keys, an unfinished file. `check` never writes.
- **Used tokens:** 50 at once have one winner, files without a valid id, another bucket of the same storage.
- **File replaced during a read:** the read starts over and returns the new version.
- **Requests to S3** (`tests/requests.rs`), with a server that can fail: one `GET` for a whole file and for a missing one; the start of a file and another part of it take one each, with and without encryption; another range asks for the size first; after a broken connection only the rest is requested, and not if the file is another one by then; a failed request is repeated.
- **Objects:** all of a bucket or a tenant, without unfinished uploads and foreign files.
- **Delete:** all parts are gone, a repeat succeeds, neighbouring objects are untouched.
- The same suite runs against the filesystem and an S3-compatible server.
