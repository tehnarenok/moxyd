# Second round: points 1–13 are done, 4 new ones

Date: 2026-12-27, the working copy on top of `b3feaa6`. Points 1–4, 10, 12 and 13 were tried again on the release binary, 10 also with two processes and one S3 storage (versitygw). The others were checked by reading the code and by their tests. All of them are done as described, except for point 14.

| # | Fix | Priority |
|---|---|---|
| 14 | Answers that come before the end of the body are lost | High |
| 15 | `config sdk` allows uploads that `require_tenant` refuses | Low |
| 16 | `config diff` says too little about a shorter `max_lifetime` | Low |
| 17 | The same names are written out in several places | Low |

## [x] 14. Answers that come before the end of the body are lost

`moxyd_proxy`: `handle` in `src/routes/mod.rs`, `drain` in `src/request/body.rs`

moxyd first drops the rest of the body for at most 2 seconds, then answers and closes the connection at once. A client that is still sending then gets a broken connection instead of the answer:

| Who | What | Today | With the fix |
|---|---|---|---|
| Chrome, 5 MB/s | **Repeats an upload** of 40 MB with the same token | `Failed to fetch`, 3 of 3 | 200, 3 of 3 |
| `moxyd_sdk`, a fast stream | Refused with 413 | `Refused` only 2 of 10, otherwise `Request`: broken pipe | 10 of 10 |
| `moxyd_sdk` | Time until the refusal | 2 s | 0.02 s |

- The first one is what one-time tokens are for: the answer was lost, the browser sends the file again, and can never learn the id. (Chrome does read a 4xx after a broken upload, but not a 200.)
- The second one also breaks a test: `sdk::uploads` of `moxyd_cli` failed in 6 of 8 runs on Linux.

**Fix, tried with a prototype:** answer at once, and read the rest of the body in a task **after** that. hyper keeps the connection open as long as somebody reads the body.

- [x] Refused: `tokio::spawn(drain(…))` instead of `drain(…).await`, still for at most 2 seconds.
- [x] Repeated (200): read the body to the end, because a browser looks at the answer only then. Limited like an upload: `upload_idle_timeout` between two parts, and `max_size` in total.
- [x] `Expect: 100-continue` stays as it is: nothing is read, nothing is sent.
- [x] Test `refused_upload_gets_its_status`: its last part expects the answer after 1.5 seconds or later. It now comes at once.
- [x] New test: a repeated upload that takes longer than 2 seconds gets its 200.
- [x] Specs: `moxyd_proxy` section 4, and `moxyd_sdk` section 5, "returns after about 2 seconds".

## [x] 15. `config sdk` allows uploads that `require_tenant` refuses

`moxyd_config`: `sdk_config` in `src/sdk/mod.rs`

A bucket with `require_tenant: true` and a rule with `no_tenant: true, ops: [read, write]` gets `"no_tenant": {"ops": ["read", "write"]}` in the file. The SDK then makes an upload URL that is always 400, and `upload` fails with `Request("unexpected status 400")`, which looks like a problem of the network. `moxyd token write` already refuses this.

- [x] Leave out `write` and `write_many` there if the bucket has `require_tenant`, and the whole place if nothing is left. `read` stays: older objects without a tenant can be read.
- [x] Test, and a sentence in section 2 of the spec of `moxyd_sdk`.

## [x] 16. `config diff` says too little about a shorter `max_lifetime`

`moxyd_config`: `lifetime` in `src/changes/issuers.rs`

`read_url: 7d -> 1d` prints "a backend may use longer ones". But moxyd checks the limit at every request, so **links and cookies that are already out and live longer are 401 at once**. Tried: a URL signed for 5 days was 200 before the change and 401 after it.

- [x] Message: "7d -> 1d, longer ones are 401, also those that are already out". It stays a warning: it depends on what the backends use.
- [x] The same in the table of section 10 of the spec.

## [x] 17. The same names are written out in several places

- `op_name` in `moxyd_config` (`src/changes/issuers.rs`) and in `moxyd_sdk` (`src/error/mod.rs`), and as text in `moxyd_cli` (`src/commands/token.rs`).
- `format_name(OutputFormat)` in `moxyd_core`, `moxyd_proxy` and `moxyd_config`.

- [x] `Op::name()` in `moxyd_auth` and `OutputFormat::name()` in `moxyd_image`, used everywhere.

---

# Review of the whole project

Date: 2026-12-27, commit `b3feaa6`. All crates together: the code, and the release binary with a filesystem and an S3 storage (versitygw).

**Result:** the crates fit together, and no way around the access check was found. Two things must be fixed before real use, points 1 and 4. The second part of this file describes what was decided to be built next.

| # | Fix | Priority |
|---|---|---|
| 1 | A page with many new images: most of them are 503 | High |
| 4 | A wrong encryption key is not noticed at the start | High |
| 2 | Uploads can block all images of all buckets | Medium |
| 3 | Memory for uploads of files has no limit | Medium |
| 5 | `files` without `allow` still refuse text files | Medium |
| 6 | Empty environment variables break `serve` | Medium |
| 7 | `delete` is accepted in `ops`, but not implemented | Low |
| 8 | Every log line of a request has the path three times | Low |

| # | New | |
|---|---|---|
| 9 | `read_url`: signed URLs as an operation of their own | Changes the config |
| 10 | Write tokens that work once | Changes the token format |
| 11 | `exists` with a signature | Changes signed URLs |
| 12 | `moxyd_sdk`, and `moxyd config sdk`, which makes its config | After 9–11 |
| 13 | `moxyd config diff` | Independent |

**Order:** 1 and 4, then 2, 3, 5 and 6. Then 9–11 together, because all of them change tokens, signatures and test vectors. Then 12, then 13. Points 7 and 8 at any time.

Every point also needs its changes in the specs, which are named there.

# Fixes

Measured on 2 CPU cores, so with `max_jobs: 1`, and with a HEIC of 24 megapixels and 5.7 MB.

## [x] 1. A page with many new images: most of them are 503

`moxyd_core`: `src/generate`, `src/upload/images.rs`, sections 6 and 7 of the spec

60 photos with `mode: lazy`, as in the example for a family archive. Then a page asks for all 60 previews at once, as browsers do with HTTP/2:

| Config | 200 | 503 |
|---|---|---|
| Defaults, first visit | 16 | 44 |
| Defaults, second visit | 32 | 28 |
| `max_queue: 100`, `queue_timeout: 5m` | 47 | 13 |

Browsers do not repeat an `<img>` after a 503, so the user sees broken images. No config solves it: first `max_queue` is full, then `source_memory`, and nobody waits for that.

The same at the upload with `default_sync`: with 6 uploads at once all 60 previews are stored, with 30 at once only 16.

**How:** generations wait in a line **before** they take memory or read the original. Who waits there holds nothing, so this cannot block forever. "Nobody waits for memory" stays true for uploads, which could hold a part of it.

- [x] In `make`, before `load_source`: first wait for a turn, then for the memory of the whole original, taken at once. `max_jobs + 1` turns, so that the next original is already read while an image is processed. If the image queue is `Busy`, because uploads fill it, go back to waiting.
- [x] Two new limits in `limits`: `variant_wait: 50s`, below the 60 seconds of nginx, and `max_waiting_variants: 1000`. Beyond them it is 503 as today. The generation itself goes on, so a reload shows the image.
- [x] Variants that an upload skipped because of `Busy` go into the same line after the response. They read the original from the storage again, so that nothing is held while they wait.
- [x] Example for the family archive in the root spec: `mode: default_sync` instead of `lazy`.
- [x] Tests: 60 requests for 60 missing variants with a small queue are all 200. 30 uploads at once: a moment later all variants are stored.

## [x] 4. A wrong encryption key is not noticed at the start

`moxyd_storage`: `Storage::check`, sections about encryption and startup

`MOXYD_KEY_1` was replaced with another key under the same id. `config check --connect`, `serve` and `ping` succeed. Old objects are 500, and **new ones are stored with the new key**. After that, a part of the bucket needs one key and a part the other, both with id 1, and nothing says which.

This can lose data: with `MOXYD_KEY_1=$(moxyd key generate)` in a start script, every restart makes a new key, and everything works until somebody opens an old file.

**How:** a small file per storage and key id, `<prefix>/moxyd_keys/<id>`, with a known content, encrypted with this key.

- [x] At the start, for every key in the config: if the file is there, decrypt it. If that fails, do not start: "encryption key 1 is not the one that was used in this storage".
- [x] If the file is missing, `serve` writes it, only if it does not exist yet (see point 10 for how), so that several replicas can start at once. The loser reads the file of the winner.
- [x] `config check --connect` only reads it and never writes.
- [x] Only for storages that have a bucket with `encryption: true`.
- [x] Tests: another key under the same id, a new id, an existing storage without the file, two starts at the same time.

## [x] 2. Uploads can block all images of all buckets

`moxyd_core`: `src/lib.rs`, `src/memory`, section 7 of the spec

The announced size of an image is taken from `source_memory` at once. 13 connections announced 256 MiB together and sent 3 bytes each. Then, in **every** bucket, uploads of images and variants that are not stored yet were 503, for up to `image_upload_timeout` (5 minutes).

A reverse proxy that receives the whole request before it passes it on, as nginx does by default, prevents this. Others pass the body on at once, see the documentation in point 3.

- [x] Two limits instead of one: `limits.upload_memory: 256MiB` for images that are being uploaded, and `limits.source_memory: 256MiB` for originals read for variants. Uploads can then never stop anyone from reading.
- [x] `Core::new` checks both against the largest `images.max_size`.
- [x] Test: the scenario above, with a read in another bucket.

## [x] 3. Memory for uploads of files has no limit

`moxyd_core`: `src/upload/files.rs`; `moxyd_storage`: `S3_PART_SIZE`

Files are streamed, but S3 takes a large file only in parts of at least 5 MiB, so every upload collects one part in memory. It is 8 MiB now, and nothing limits the number of uploads: 100 slow connections took 883 MB. It is not a leak, but the memory is not returned to the system, so one peak counts for the limit of a container until the restart.

- [x] `S3_PART_SIZE`: 5 MiB. One file can then have up to about 48 GiB.
- [x] `limits.file_uploads: 32` for the whole process, taken before the body is read. More is `Busy`. The worst case is 160 MiB.
- [x] Documentation, root spec, section 9: moxyd needs a reverse proxy for TLS. It should also **buffer requests**, so that slow clients do not hold memory of moxyd. nginx does it by default (`proxy_request_buffering on`), Caddy and Traefik only if it is turned on.
- [x] Test: one upload more than the limit is 503, and works after another one has ended.

## [x] 5. `files` without `allow` still refuse text files

`moxyd_config`: `UNKNOWN`; root spec, section 2

With `files: { enabled: true }`, a `.txt` and a `.csv` are 415, also old `.doc` and `.xls`. The comment in the spec says "omit to allow all", but `unknown: deny` is the default and still applies.

**Decided:** without `allow`, the default of `unknown` is `allow`. With `allow`, it is `deny`. This is safe, because files are always sent as `attachment` with `nosniff`.

- [x] Change the default, the comment in the example and the table of defaults.
- [x] Tests: all four combinations of `allow` and `unknown`, set and not set.

## [x] 6. Empty environment variables break `serve`

With `OTEL_EXPORTER_OTLP_ENDPOINT=` moxyd does not start, and an empty `STDOUT_LOGS_FILTER` hides all `info` logs. Common with `${VAR:-}` in docker-compose.

**Done differently:** `moxyd_cli` removes empty variables from its own environment at the start, so `tracing-utils` stays as it is. This also covers the libraries below it.

- [ ] `tracing-utils`: treat an empty variable like a missing one, in `src/init/mod.rs` (endpoints, `OTEL_SERVICE_NAME`) and `src/init/presets.rs` (filters). Optional now, for other programs that use it.
- [x] `moxyd_cli`: a test for both cases, and a sentence in section 4 of the spec.

## [x] 7. `delete` is accepted in `ops`, but not implemented

`ops: [delete]` and `max_lifetime.delete` have no effect yet. The root spec, section 10, says that such options are rejected at startup.

- [x] Reject them, and take them out of the full example until deletion exists.

## [x] 8. Every log line of a request has the path three times

`moxyd_cli`: `src/telemetry`

Method and path are in the line itself, in `tracing.span` and in `tracing.spans`. A line has about 900 bytes, most of it repeated.

- [x] Turn off `span` and `spans` in the `JsonFormatter`, and check that `trace_id` stays.

# New

## [x] 9. `read_url`: signed URLs as an operation of their own

`moxyd_auth`: `Op`, `UrlAccess::allowed`; `moxyd_config`; `moxyd_cli`: `token`

Today `read` allows both read tokens and signed URLs. They become independent, one operation for each kind of access:

| `ops` | What the issuer can hand out |
|---|---|
| `read` | Only read tokens: everything of one user, a tenant or a bucket |
| `read_url` | Only signed URLs, each for one object |

- With only `read_url`, a backend cannot hand out wide access, not even by mistake. With only `read`, nobody can make a link that can be passed on.
- It protects only partly if a secret leaks: who knows the id of an object can sign a URL for it. Ids are random, and there is no list of objects over HTTP.

- [x] `Op::ReadUrl`, `read_url` in the config. `UrlAccess::allowed` asks for it instead of `Op::Read`.
- [x] Rename `max_lifetime.url` to `max_lifetime.read_url`, so that the names are the same.
- [x] Both examples in the root spec, and `moxyd token url`, which checks the rules before it prints.
- [x] Tests: each operation alone does not allow the other kind of access.

## [x] 10. Write tokens that work once

`moxyd_auth`: `Upload`, payload of the token; `moxyd_core`: `src/upload`; `moxyd_storage`

One token stores at most one object. A repeated request with the same token returns the **same answer** and does not store anything again. This also fixes the known limit of v1 that a retry can create a second object.

**Token:** `{"write":{"to":[…],"type":"images","once":"<16 random bytes, base64url>"}}`. Without random bytes, two tokens of the same second would be identical.

| Token | Needs in `ops` |
|---|---|
| With `once` | `write` |
| Without it, can be used until it expires | `write_many`, for scripts and imports |

**Used tokens** are files in the storage of the bucket: `<prefix>/moxyd_used/<unix day of expiry>/<name>`. The name is the hex SHA-256 of the token without its signature. The content is the id of the object.

**Upload:**

1. Check the token. Then look for its file. If it is there: read `_meta` of this object and return the same JSON with 200, without reading the body.
2. If an upload with the same token is running in this process: `Busy`.
3. Upload as today, up to `_meta`.
4. Write the file of the token, **only if it does not exist yet**. If it does, somebody was faster: delete the own object and return the one of the winner.
5. Write `_meta`.

- The token is used up only at the end, so a broken connection does not cost it.
- If the file exists but the object has no `_meta`, for example after a crash between steps 4 and 5, the answer is 409 `already_used`. The client needs a new token.
- Costs one read and one write in the storage per upload.
- Old days are removed by `gc`, or by a lifecycle rule for `moxyd_used/` on S3. `export` and `list` do not see this folder.

**Writing only if the file does not exist,** tried with 50 attempts at once:

| Storage | Winners |
|---|---|
| S3 (versitygw), `write_with(…).if_not_exists(true)` | Always one |
| Filesystem without `atomic_write_dir` | Always one |
| Filesystem **with** `atomic_write_dir`, as `moxyd_storage` uses it | **Up to all 50** |

R2 documents that at most one write succeeds. So on the filesystem these files, and those of point 4, must be written by an operator without `atomic_write_dir`. A file can then be empty for a moment, or after a crash: that means "in use, no answer yet", so 409.

- [x] Token, `Op::WriteMany`, test vectors, and `Signer`, which makes `once` by default.
- [x] `Storage::create_new`, or a similar function, for small files outside of `moxyd_data`.
- [x] The steps above in `moxyd_core`, and 409 in the table of errors of `moxyd_proxy` and of the root spec.
- [x] `moxyd token write` makes a token for one use, `--many` one without `once`.
- [x] Root spec: section 6, and take "one-time write tokens" out of "Not in v1".
- [x] Tests: repeated after success, after a broken connection and after a lost response; 20 uploads with one token at once leave one object; two processes with one storage; a crash between steps 4 and 5.

## [x] 11. `exists` with a signature

`HEAD …/<type>/<id>` accepts only a read token. An issuer that has only `read_url` or `write` could not check whether an object exists, and `exists` of the SDK would not work for it.

- [x] A third form of signed URLs, `for=exists`. Line 7 of the signed text is `?`, which can never be a name (`*` already means all variants). It allows only this `HEAD`, and gives no access to the content.
- [x] Allowed with `read`, `read_url` or `write` for this place: whoever may upload there may ask whether an upload exists.
- [x] Test vectors, `Credentials` of `moxyd_core`, root spec, sections 4 and 6.

## [x] 12. `moxyd_sdk` and `moxyd config sdk`

Specified in [`packages/moxyd_sdk/SPEC.md`](packages/moxyd_sdk/SPEC.md). Start after points 9–11, otherwise tokens and signatures change under it.

- [x] `Parameter` moves from `moxyd_core` to `moxyd_types`, behind a feature.
- [x] `moxyd_sdk`.
- [x] `moxyd config sdk <issuer>` prints the config for the backend of this issuer, without the secret. `Config::for_sdk` in `moxyd_config`, section 3 of the spec of `moxyd_cli`.

## [x] 13. `moxyd config diff <old> <new>`

Finds changes that break a running installation before they are deployed. Specified in `moxyd_config/SPEC.md`, section 10, and `moxyd_cli/SPEC.md`, section 3.

- [x] `Config::changes` in `moxyd_config`.
- [x] The command, with errors and warnings, and `--fail-on error|warn|never` for CI.
- [x] `--no-env`, shared with `config sdk`.

# Checked, no findings

- All 359 tests with all features, including both memory tests. `clippy` and `fmt` are clean. The tests of `moxyd_storage` also on S3.
- Uploads of HEIC, JPEG and PNG to both storages, with and without a tenant. Reading with a cookie, a signed URL and a signed template. A template does not give access to the original.
- `config check`, `token`, `export` (63 files, the photo is identical) and `ping`.
- A storage folder that does not exist: moxyd does not start and does not create it.
- Memory after many images: 167 MB after three rounds of 16 photos, no growth.

**Not checked:** macOS, AWS S3 and R2, a real browser and CDN.

# Missing for the first real use

- `README.md` is empty. It needs at least a small config, a reverse proxy with TLS, and `moxyd key generate`.
- No `Dockerfile` and no CI.
- `cdn: revalidate` is not tested with a CDN yet, step 8 of the plan.
