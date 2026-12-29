# moxyd_cli specification

The only binary, `moxyd`. It connects the other crates with the outside: arguments, environment, files, signals, output and telemetry.

| In scope | Out of scope |
|---|---|
| Command line, exit codes, output | What the config means: `moxyd_config` |
| Reading the config file and the environment | Access, storage, images: `moxyd_core` |
| Signals, order of start and stop | HTTP, waiting for running requests: `moxyd_proxy` |
| Logs, spans and metrics: setup and export, and those of requests | All others: every crate, with `tracing` only |
| Tokens and keys by hand | How they are built: `moxyd_auth` |

**Principles**

- As little logic as possible. What could be useful without a command line belongs in another crate.
- **Results go to stdout, everything else to stderr.** So `KEY=$(moxyd key generate)` always works. `serve` has no result, its logs go to stdout.
- Tokens, signatures, keys and values of variables never appear in logs or errors. The only output with secrets is the result of `key` and `token`.

## 1. Commands

```
moxyd serve
moxyd ping
moxyd config check [--connect]
moxyd config sdk <issuer> [--key <id>] [--no-env]
moxyd config diff <old> <new> [--fail-on error|warn|never] [--no-env]
moxyd key generate
moxyd token read <area>... [--lifetime 1h]
moxyd token write <area> files|images [--max-size 10MiB] [--lifetime 5m] [--url] [--many]
moxyd token url <url> [--lifetime 1d]
moxyd export <bucket> <dir> [--tenant <name>[/<value>]]
```

| Option | Meaning |
|---|---|
| `-c`, `--config <path>` | Config file. Otherwise `MOXYD_CONFIG`, otherwise `moxyd.yaml` in the current folder. For all commands except `key` and `config diff` |
| `--key <id>` | For `token` and `config sdk`: which key signs. Needed only if there is more than one, in the config or for the issuer |
| `--no-env` | For `config sdk` and `config diff`: variables do not have to be set, see `config sdk` |
| `--version`, `--help` | |

| Exit code | When |
|---|---|
| 0 | Success. For `serve`: stopped by a signal |
| 1 | Failed while running: storage not reachable, port in use, some files not exported |
| 2 | Wrong arguments or invalid config. Nothing was done. `ping` returns 1 for an invalid config |

Sizes and durations use the parsers of `moxyd_types`, as in the config. Arguments: `clap`.

An invalid config prints every problem of `moxyd_config::Error` on its own line, with its path. A file that cannot be read is treated the same.

## 2. `serve`

1. Install the handlers of signals. As process 1 of a container, moxyd would otherwise ignore SIGTERM.
2. Read and parse the config.
3. Start telemetry, section 5.
4. `Core::new`, then `Core::prepare`. If a storage is not reachable, or an encryption key is not the one that was used there, exit with 1: wrong credentials show at the start, and restarting is the job of Docker or systemd.
5. `Proxy::new`, router with the layer of section 6.
6. Open the port. Only now, so `/ping` never answers before moxyd is ready.
7. `Proxy::serve` until SIGTERM or SIGINT. It shuts down the connections and `Core` within `shutdown_timeout`.
8. Send the remaining telemetry, at most `TELEMETRY_TIMEOUT` (5 seconds).

- **A signal during steps 2 to 6** stops at once with code 0.
- **A second signal** during step 7 or 8 stops at once with code 1, for someone who presses Ctrl+C twice.
- One line at `info` when it is ready, with the version, the address and the number of buckets, and one when it has stopped.
- `stop_grace_period` of Docker must be longer than `shutdown_timeout` + `TELEMETRY_TIMEOUT`, so 40 seconds with the defaults.

## 3. Other commands

They need no running moxyd, except `ping`.

### `ping`

Asks `/ping` of the moxyd with this config, and exits with 0 or 1 after at most 3 seconds. An invalid config is 1 too, because Docker reserves 2. Only wrong arguments are 2, like everywhere. For `HEALTHCHECK` in images without `curl`:

```dockerfile
HEALTHCHECK CMD ["moxyd", "ping"]
```

It uses the port of `server.listen`, and 127.0.0.1 or ::1 if that is `0.0.0.0` or `::`. One request written by hand to a `TcpStream`, an HTTP client is not needed.

### `config check`

Everything that `serve` checks without the network: `Config::parse` and the constructors of `Core` and `Proxy`. With `--connect` also `Core::check`: are the storages reachable, and are the encryption keys the right ones? It writes nothing.

Then it prints what applies after inheritance, because `access: public` in a bucket also opens its tenants:

```
BUCKET     TENANT  ACCESS   TTL    SERVE_ORIG  CDN   MAX_AGE  URL
my-bucket  -       private  never  no          none  1d       https://my-bucket.example.com/moxyd/my-bucket
my-bucket  public  public   never  no          none  1d       https://my-bucket.example.com/moxyd/my-bucket/public
my-bucket  users   private  90d    yes         none  1d       https://my-bucket.example.com/moxyd/my-bucket/users/{user_id}
```

The values come only from `Config`, so the table shows exactly what the other crates get. `-` stands for objects without a tenant. Sorted by bucket and tenant, `-` first.

### `config sdk`

Prints the config that a backend needs for `moxyd_sdk`, as JSON:

```
moxyd config sdk backend > ../backend/moxyd-sdk.json
```

- The backend is chosen by the name of its issuer. The file has only the buckets and tenants of its rules, with the operations that it may use there, and what the SDK has to know about them: `public_url`, names of variants, `pattern`, maximum lifetimes. The format is in the [spec of `moxyd_sdk`](../moxyd_sdk/SPEC.md), section 2.
- **Never the secret.** stderr says which one belongs to the file: "the SDK also needs the secret of the key `backend-1`". So the file can be committed.
- Always the same text for the same config, sorted by name. CI can compare it with the committed file: `moxyd config sdk backend --no-env | diff - moxyd-sdk.json`.
- `--no-env` works without the secrets of the installation: a variable that is not set gets a placeholder, 32 bytes in base64 that are derived from its name. This fits every key and text. A setting where it does not fit, such as a duration, is an error that names the variable. So is a placeholder in the printed file, for example in `public_url`.
- An unknown issuer is an error that lists the known ones. So is an issuer without rules.

`moxyd_config` builds it (`Config::for_sdk`), this command only prints.

### `config diff`

Shows what a new config breaks **before** it is deployed:

```
$ git show main:moxyd.yaml | moxyd config diff - moxyd.yaml --no-env
error  data    buckets.family.tenants.users.ttl           90d -> 30d, older objects expire at once
error  links   buckets.family.images.variants.small       removed, its URLs are 404
warn   access  buckets.archive.ttl                        30d -> never, expired objects can be read again
warn   cost    buckets.family.images.variants.preview     all its images are made again
warn   check   issuers.backend                            the config for `moxyd_sdk` changes, make it again
2 errors, 3 warnings
```

| Level | Meaning |
|---|---|
| `error` | Something that works now stops working for sure, or it cannot be taken back |
| `warn` | It depends on the data or the use, more is possible than before, or it only costs work |

The second column says what is affected: `data`, `links`, `access`, `cost`, or `check` if somebody has to look. Every change and its level is defined in the [spec of `moxyd_config`](../moxyd_config/SPEC.md), section 10. Settings are compared after inheritance.

| `--fail-on` | Exit code 1 |
|---|---|
| `error` (default) | If there is an error |
| `warn` | If there is an error or a warning |
| `never` | Never, for a change that is wanted |

- 0 otherwise, 2 if one of the configs is invalid.
- `-` reads one of the two from stdin.
- The changes go to stdout, the line with the numbers to stderr. Without changes, stdout is empty.
- It does not look at the storage, so it cannot say whether a bucket has objects at all.
- With `--no-env`, two different variables always count as different values, even if they have the same content.

`moxyd_config` compares (`Config::changes`), this command only prints.

### `key generate`

32 random bytes in base64 (`Secret::generate`), for `encryption.keys` and for `issuers`.

### `token`

For trying out moxyd with `curl` and for scripts. A backend uses the SDK. Keys, limits and URLs come from the config.

An `<area>` is written like the path of a URL, with the meaning of the token format in the root spec, section 6:

| Area | Covers |
|---|---|
| `family` | Objects without a tenant |
| `family/*` | The whole bucket |
| `my-bucket/users/123` | One value |
| `my-bucket/users/*` | The whole tenant |

| Command | Prints |
|---|---|
| `token read` | A token for the cookie |
| `token write` | A token for one upload. With `--url` the complete URL for it. With `--many` it can be used until it expires, which needs `write_many` in `ops` |
| `token url` | The URL or template with a signature |

```
curl --data-binary @photo.heic "$(moxyd token write family images --url)"
curl --cookie "moxyd_token=$(moxyd token read family)" "https://media.example.com/moxyd/family/images/<id>/preview"
```

- **The result is checked with `Verifier` before it is printed.** A lifetime above `max_lifetime`, or an area that the issuer may not access, is an error here and not a 401 or 403 later. For an area with `*`, only the lifetime can be checked, and that `any_param` is on.
- Bucket, tenant and value must exist in the config and match `pattern`.
- `token url` refuses what would be a 404: a variant or a format that is not in the config, and `_orig` of an image without `serve_orig`. Whether the object exists is not checked.
- `token url` adds the step of one hour to which signed URLs are rounded, so its longest `--lifetime` is one hour below `max_lifetime.read_url`.
- Tokens cannot be revoked, so the default lifetimes are short.

### `export`

Decrypts all originals of a bucket into files, for a backup or for leaving moxyd:

```
<dir>/<tenant>/<value>/images/<id>.heic
```

Objects without a tenant are directly in `<dir>/images` and `<dir>/files`, like in URLs.

- Only originals. Variants can be made again.
- Expired objects are included as long as they are stored.
- SHA-256 is compared with `_meta`. A file is written under a temporary name and renamed when it is complete and correct.
- **It can be repeated:** a file that exists with the right size is skipped. So an interrupted export goes on.
- An object that cannot be read is reported with its id, and the export goes on. At the end, the number of exported, skipped and failed objects goes to stderr. If any failed, the exit code is 1.
- **A folder of the storage that cannot be read** is reported, and the export goes on with the others. The exit code is 1. On S3 there are no folders: if listing fails, only the objects found before are exported.
- **Two objects can need the same path** if a tenant is called `images` or `files` and its value is the name of an exported file, such as `<id>.jpg`. The one that comes second is reported and counted as failed, and the export goes on.
- Several objects at once, `EXPORT_JOBS = 8`.
- The files are **not encrypted**, and the command says so. Only the user who runs it can read them: files have the mode `0600`, new folders `0700`. Folders and complete files that are already there keep theirs.

Lists objects with `moxyd_storage` and reads them without `Credentials` through `moxyd_core`, see section 7. Before that it runs `Core::check`, because a missing S3 bucket can look like an empty one. If the folder cannot be written, for example because the disk is full, it stops at once.

## 4. Environment

| Variable | Meaning |
|---|---|
| `MOXYD_CONFIG` | Path of the config file |
| `RUST_LOG` | Filter for everything below. Default for stdout: `warn,moxyd=info` |
| `STDOUT_LOGS_FILTER`, `OTEL_LOGS_FILTER`, `OTEL_TRACES_FILTER` | Instead of `RUST_LOG`, for one output |
| `OTEL_EXPORTER_OTLP_ENDPOINT`, `…_LOGS_ENDPOINT`, `…_TRACES_ENDPOINT` | Where to export. Without them nothing is exported |
| `OTEL_SERVICE_NAME` | Default: `moxyd` |

**An empty variable counts as one that is not set**, because `${VAR:-}` in a file for Docker Compose makes such ones. `tracing-utils` and the libraries below it do not see it that way, so moxyd removes empty ones (`OTEL_*`, `RUST_LOG`, `STDOUT_LOGS_FILTER`) from its own environment at the very start, before there is a second thread.

These are not in the config file, because they are the same for every program that uses `tracing-utils`. All other variables are used only through `${NAME}` in the config.

## 5. Telemetry

**All of the setup is here,** with [`tracing-utils`](https://github.com/tehnarenok/rs-utils/tree/main/crates/tracing), which is shared with other projects. The other crates only use `tracing` and do not know about it.

`tracing-utils` writes logs as JSON to stdout, and exports logs and traces over OTLP with gRPC. What moxyd sets:

| Setting | Value | Why |
|---|---|---|
| `with_otel_service_name` | `moxyd`, if `OTEL_SERVICE_NAME` is not set | The setting would win over the variable |
| `with_logs_env_filter` | `warn,moxyd=info`, if neither `STDOUT_LOGS_FILTER` nor `RUST_LOG` is set | The default is only errors. That fits if a collector gets the rest, but most small installations have none |
| `with_otel_tracer_name` | `moxyd` | |
| `with_json_logs_formater` | Without `span` and `spans` | The line of a request has the method and the path already. `trace_id` stays, it is a field of its own |
| Features | The default ones | `otel_logs_custom_processor` is not needed: without it, all batches arrived in a test |

- **Dependency** by git with a fixed `rev`. `moxyd_cli` can then not be published on crates.io, which is fine for a binary.
- `init` runs inside of the Tokio runtime, the gRPC client needs it.
- **The end of the export is limited by moxyd.** The function that `init` returns has no time limit. With a collector that accepts connections but does not answer, it took 11 seconds. It therefore runs on a thread of its own, and moxyd waits for it at most `TELEMETRY_TIMEOUT`.
- If the collector is not reachable, data is dropped, an error is logged, and requests are not affected.
- **`debug` and `trace` of crates that use `log` are removed when compiling,** with `max_level_info` of `log`. `reqsign`, which signs requests to S3, writes the secret key at `debug`, and with a filter alone `RUST_LOG=debug` would turn it on again. The logs of OpenDAL at these levels are lost too. `tracing` is not affected.
- Panics are logged as `error!`, so that they are in the same format.
- `opentelemetry` and `tracing-opentelemetry`, which section 6 needs for `traceparent`, must have the same version as in `tracing-utils` (0.32 and 0.33). Otherwise the parent is silently ignored.
- Its gRPC client brings `ring` as a second TLS library next to `aws-lc-rs` of OpenDAL. Both work in one process, this was tried.

Only `serve` uses it. The other commands write warnings and errors of the other crates as text to stderr, with `tracing-subscriber` alone. With colors only in a terminal, and not if `NO_COLOR` is set.

**Metrics are recorded, but not exported yet.** They are events of `tracing` (section 6), which nobody turns into metrics today. That needs a new optional feature of `tracing-utils`, `otel_metrics`, with `tracing_opentelemetry::MetricsLayer` and an OTLP exporter. It cannot be added from outside, because `init` installs the subscriber itself. In moxyd, only the version of `tracing-utils` changes then. This was tried with the layer and the events of moxyd.

## 6. Logs, spans and metrics

Every crate creates its own, with `tracing` only. Where they go is decided in section 5. **Never in any of them:** tokens, signatures, keys and the query of a URL.

### Requests

A layer around the router of `moxyd_proxy`. It creates a span for every request and one log line at `info` when the response starts:

| Field | Example |
|---|---|
| `http.request.method` | `GET` |
| `url.path` | `/moxyd/my-bucket/users/123/images/01a2…/small` |
| `http.response.status_code` | `200` |
| `error.type` | `too_large`, the same as `error` in the JSON. Only for errors |
| `duration_ms` | `12` |

- **Never the query,** because it can contain a token or a signature, and never the headers `Cookie`, `Authorization` and `Referer`.
- The path contains values of tenants, for example user ids. Who must not log them turns the lines off with `RUST_LOG=warn`.
- If the client goes away while it waits, the line is "request without a response", with the `error.type` `disconnected`. An upload that breaks off is a 400 instead, although nobody gets it.
- `/ping` is not logged and has no span.
- `traceparent` of the request continues the trace of the reverse proxy.
- Written by hand: the ready layer of `axum-tracing-opentelemetry` also records the query, and so tokens.

### Logs

| Level | For | Examples |
|---|---|---|
| `error` | Something is broken, somebody has to look | The storage failed, a damaged file, a panic |
| `warn` | It goes on, but not as it should | "too busy" with `limit`, the setting that could be raised, such as `limits.file_uploads`. A storage that is asked again after an error. Work that was cut off by the shutdown |
| `info` | What happens. One line per request and per upload | "stored an upload" with the new id, which is not in the path of the request. An interrupted upload. Start, stop, a new encryption key |
| `debug` | Every step, and why something was refused | Each access to the storage, decoding and encoding, the reason of a 401 or of "too large" |
| `trace` | Metrics, see below | |

- An object is written like in its URL: `object=my-bucket/users/123/images/01a2…`, so one search finds all lines about it.
- An error is logged once, where it happens. Whoever passes it on does not log it again.

### Spans

An upload, then the first requests for a variant that is made at the upload, and for one that is not. The accesses to the storage are named by what they read or write:

```text spans
storage check
POST
  upload
    storage read_token
    receive body
    process image
      wait for memory
      wait for a thread
      decode
      transform
      encode
    storage write: original
    storage write: variant
    storage use_token
    storage write: metadata
GET
  storage read: variant
GET
  storage read: variant
  make variant
    storage read: metadata
    storage read: variant
    wait for a turn
    wait for a place
    wait for memory of the original
    storage read: original
    process image
      wait for memory
      wait for a thread
      decode
      transform
      encode
    storage write: variant
  wait for variant
```

- **Every place where something waits has a span of its own.** They show which limit is too low:

| Span | Waits for | Setting |
|---|---|---|
| `wait for other tiles` | The tiles of another image. Only for variants with `tiles` | – |
| `wait for another large original` | Only if this one needs more than half of the memory | `limits.source_memory` |
| `wait for a turn` | Another variant to be finished | `image_processing.max_jobs` |
| `wait for a place` | The queue, together with uploads | `image_processing.max_queue` |
| `wait for memory of the original` | | `limits.source_memory` |
| `wait for memory` | Memory for the decoded picture | `image_processing.max_memory` |
| `wait for a thread` | | `image_processing.max_jobs` |

- `make variant` belongs to the first request that needs the variant, or to the upload if there was too much to do. It goes on if the client goes away. **All requests that wait for it have a link to it** in `wait for variant`, because they can be in other traces.
- `upload` also goes on without the client, after the last byte.
- `storage read` ends with the first bytes. The rest is read while it is sent, as fast as the client is. `storage write` of a file lasts as long as the client sends.
- `encode` of a variant with tiles has the field `tiles`: how many it made.
- `decode` and `encode` have the field `threads`: how many of them the image got, see `image_processing.max_job_threads`.
- All are at `info`, so they are exported by default.

### Metrics

| Name | Kind | Attributes | |
|---|---|---|---|
| `moxyd.request.duration_ms` | histogram | `http.request.method`, `http.response.status_code`, `error.type` | Until the response starts |
| `moxyd.request.active` | counter | – | Now |
| `moxyd.upload.count` | monotonic_counter | `bucket`, `media`, `result` | `stored`, `repeated`, `refused`, `interrupted`, `busy`, `failed` |
| `moxyd.upload.bytes` | monotonic_counter | `bucket`, `media` | Stored originals |
| `moxyd.upload.active` | counter | – | Now |
| `moxyd.variant.reads` | monotonic_counter | `bucket`, `variant`, `source` | `storage`, or `made` if somebody had to wait for it |
| `moxyd.variant.duration_ms` | histogram | `bucket`, `variant`, `result` | Making one after the upload, with all waiting. `made`, `busy`, `failed` and others |
| `moxyd.variant.wait_ms` | histogram | – | For a turn, with the waits for other tiles and for another large original |
| `moxyd.variant.waiting` | counter | – | Now without a turn. The limit is `limits.max_waiting_variants` |
| `moxyd.image.jobs` | monotonic_counter | `result` | `ok`, `refused`, `busy`, `failed` |
| `moxyd.image.queued` | counter | – | Images in the queue or in work now. The limit is `image_processing.max_queue` |
| `moxyd.image.running` | counter | – | Threads in use now. The limit is `image_processing.max_jobs` |
| `moxyd.image.wait_ms` | histogram | – | For memory and a thread |
| `moxyd.image.decode_ms` | histogram | `format` | Of the uploaded image |
| `moxyd.image.transform_ms` | histogram | – | Resizing and others |
| `moxyd.image.encode_ms` | histogram | `format` | Of the result |
| `moxyd.storage.duration_ms` | histogram | `storage`, `operation`, `result` | Only the time in the storage, without waiting for the client |
| `moxyd.storage.retries` | monotonic_counter | `storage`, `operation` | |

- **A metric is an event of `tracing`** with the target `moxyd::metrics` and the level `trace`, for example `histogram.moxyd.image.decode_ms = 12.5, format = "jpeg"`. `moxyd_types` has a macro for it, `metric!`. So no crate needs OpenTelemetry, and as long as nobody listens, one costs about a nanosecond.
- They can be seen without any export: `STDOUT_LOGS_FILTER=moxyd::metrics=trace`. This also turns them on with `RUST_LOG=trace`.
- `monotonic_counter` only grows. `counter` goes up and down, and is 0 if nothing happens.
- **Milliseconds,** because the default buckets of OpenTelemetry fit them, and an event cannot set others.
- **Only attributes with few values,** which come from the config or from the code. Never a tenant, a path, an id, or something that a client chooses: every value would be a new time series. An unknown method is `_OTHER`.

## 7. Changes in other crates

| Crate | Change | Why |
|---|---|---|
| `moxyd_storage` | `Storage::objects`, a stream of all objects of a bucket | `export`, later `gc`, `list` and `verify` |
| `moxyd_core` | `Core::objects` and `Core::original`: reading the original and `_meta` without `Credentials`, with the check of SHA-256 | `export`. Only `moxyd_cli` calls it |
| `moxyd_core` | `Images::has_variant` | `token url` |
| `moxyd_proxy` | `PING`, the path `/ping` as a public constant. `ErrorCode` in the extensions of a response | `ping` and the layer of section 6 |
| `tracing-utils` | Later the feature `otel_metrics` | Section 5 |
| All | Logs, spans and metrics | Section 6 |

## 8. Structure

```
src/
  main.rs
  args/         commands and options
  commands/     serve, ping, config, key, token, export
  config/       finding and reading the file
  error/        reasons and exit codes
  signals/
  telemetry/    setup of section 5
  requests/     layer of section 6
```

## 9. Tests

Most run the real binary with a filesystem storage in a temporary folder.

- **`serve`:** upload and read a file, SIGTERM during a slow upload finishes it and exits with 0, a second signal ends at once. SIGTERM before it is ready. Port in use. Storage not reachable: code 1, and the port was never open.
- **Exit codes and output:** each row of the table. stdout has only the result, for every command except `serve`.
- **Config:** all problems are printed. The order of `--config`, `MOXYD_CONFIG` and `moxyd.yaml`.
- **`token`:** every printed token and URL works against `serve`. Too long a lifetime, a foreign area, an unknown key and several keys without `--key` are errors.
- **`config check`:** the table for the full example of the root spec.
- **`config sdk`:** the file for the full example of the root spec. It has no secret, no places of other issuers, and works with `--no-env` in an empty environment. The tests of `moxyd_sdk` use its output.
- **`config diff`:** the output above, every combination of `--fail-on` with errors, warnings and no changes, stdin, `--no-env` in an empty environment. No secret in the output, also with another key under the same id.
- **`export`:** files are identical to the uploaded ones, with and without encryption. Interrupted and repeated. A damaged object, an unreadable folder or a path that is taken is reported, the others are exported. The test of the unreadable folder is skipped for root, so CI should run as an ordinary user. Modes of files and folders.
- **Secrets:** a search for all secrets, tokens and signatures of the test in the whole output of `serve` at `RUST_LOG=trace`.
- **Wrong encryption key:** `serve` and `config check --connect` exit with 1.
- **Examples:** every config in `/examples` starts, and an upload can be read. `users/moxyd-sdk.json` is what `config sdk` prints.
- **Restart:** everything that was given out before still works after it, also after SIGKILL: objects, URLs, cookies, used and unused write tokens. The start changes no file.
- **Spans and metrics:** the tree and the table of section 6 are read from this file and compared with those of a real upload.
- **Telemetry:** a small gRPC server as collector gets logs and traces, also those of the last second, and a request with `traceparent` continues its trace. With a collector that is missing or never answers, requests still work, and the exit takes at most `TELEMETRY_TIMEOUT` longer.

## 10. Later

- `token delete`, together with deletion.
- `gc`, `list` and `verify`, v2.
- Reloading the config on SIGHUP.
