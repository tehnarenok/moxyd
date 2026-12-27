# moxyd_cli specification

Status: draft, 2026-12-27

The only binary, `moxyd`. It connects the other crates with the outside: arguments, environment, files, signals, output and telemetry.

| In scope | Out of scope |
|---|---|
| Command line, exit codes, output | What the config means: `moxyd_config` |
| Reading the config file and the environment | Access, storage, images: `moxyd_core` |
| Signals, order of start and stop | HTTP, waiting for running requests: `moxyd_proxy` |
| Logs and traces: setup and export | Creating them: every crate, with `tracing` only |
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
moxyd key generate
moxyd token read <area>... [--lifetime 1h]
moxyd token write <area> files|images [--max-size 10MiB] [--lifetime 5m] [--url]
moxyd token url <url> [--lifetime 1d]
moxyd export <bucket> <dir> [--tenant <name>[/<value>]]
```

| Option | Meaning |
|---|---|
| `-c`, `--config <path>` | Config file. Otherwise `MOXYD_CONFIG`, otherwise `moxyd.yaml` in the current folder. For all commands except `key` |
| `--key <id>` | For `token`: which key signs. Needed only if the config has more than one |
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
4. `Core::new`, then `Core::check`. If a storage is not reachable, exit with 1: wrong credentials show at the start, and restarting is the job of Docker or systemd.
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

Everything that `serve` checks without the network: `Config::parse` and the constructors of `Core` and `Proxy`. With `--connect` also `Core::check`.

Then it prints what applies after inheritance, because `access: public` in a bucket also opens its tenants:

```
BUCKET     TENANT  ACCESS   TTL    SERVE_ORIG  CDN   MAX_AGE  URL
my-bucket  -       private  never  no          none  1d       https://my-bucket.example.com/moxyd/my-bucket
my-bucket  public  public   never  no          none  1d       https://my-bucket.example.com/moxyd/my-bucket/public
my-bucket  users   private  90d    yes         none  1d       https://my-bucket.example.com/moxyd/my-bucket/users/{user_id}
```

The values come only from `Config`, so the table shows exactly what the other crates get. `-` stands for objects without a tenant. Sorted by bucket and tenant, `-` first.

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
| `token write` | A token. With `--url` the complete URL for the upload |
| `token url` | The URL or template with a signature |

```
curl --data-binary @photo.heic "$(moxyd token write family images --url)"
curl --cookie "moxyd_token=$(moxyd token read family)" "https://media.example.com/moxyd/family/images/<id>/preview"
```

- **The result is checked with `Verifier` before it is printed.** A lifetime above `max_lifetime`, or an area that the issuer may not access, is an error here and not a 401 or 403 later. For an area with `*`, only the lifetime can be checked, and that `any_param` is on.
- Bucket, tenant and value must exist in the config and match `pattern`.
- `token url` refuses what would be a 404: a variant or a format that is not in the config, and `_orig` of an image without `serve_orig`. Whether the object exists is not checked.
- `token url` adds the step of one hour to which signed URLs are rounded, so its longest `--lifetime` is one hour below `max_lifetime.url`.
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

These are not in the config file, because they are the same for every program that uses `tracing-utils`. All other variables are used only through `${NAME}` in the config.

## 5. Telemetry

**All of the setup is here,** with [`tracing-utils`](https://github.com/tehnarenok/rs-utils/tree/main/crates/tracing), which is shared with other projects. The other crates only use `tracing` and do not know about it.

`tracing-utils` writes logs as JSON to stdout, and exports logs and traces over OTLP with gRPC. What moxyd sets:

| Setting | Value | Why |
|---|---|---|
| `with_otel_service_name` | `moxyd`, if `OTEL_SERVICE_NAME` is not set | The setting would win over the variable |
| `with_logs_env_filter` | `warn,moxyd=info`, if neither `STDOUT_LOGS_FILTER` nor `RUST_LOG` is set | The default is only errors. That fits if a collector gets the rest, but most small installations have none |
| `with_otel_tracer_name` | `moxyd` | |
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

**Metrics** are not in `tracing-utils` yet. The way for them is a new optional feature there, `otel_metrics`, with `tracing_opentelemetry::MetricsLayer`: fields such as `monotonic_counter.moxyd_uploads = 1` then become metrics, and other projects do not notice it. It cannot be added from outside, because `init` installs the subscriber itself. This belongs to the separate task for spans and metrics in all crates.

## 6. Requests

A layer around the router of `moxyd_proxy`. It creates a span for every request and one log line at `info` when the response starts:

| Field | Example |
|---|---|
| `http.request.method` | `GET` |
| `url.path` | `/moxyd/my-bucket/users/123/images/01a2…/small` |
| `http.response.status_code` | `200` |
| `duration_ms` | `12` |

- **Never the query,** because it can contain a token or a signature, and never the headers `Cookie`, `Authorization` and `Referer`.
- The path contains values of tenants, for example user ids. Who must not log them turns the lines off with `RUST_LOG=warn`.
- `/ping` is not logged and has no span.
- `traceparent` of the request continues the trace of the reverse proxy.
- Later two metrics: number and duration of requests, by method and status. Not by path, bucket or tenant, because every value would be a new time series.
- Written by hand: the ready layer of `axum-tracing-opentelemetry` also records the query, and so tokens.

Spans and metrics inside of the other crates (storage, queue of images, generation) are a separate task. Nothing has to change here for it.

## 7. Changes in other crates

| Crate | Change | Why |
|---|---|---|
| `moxyd_storage` | `Storage::objects`, a stream of all objects of a bucket | `export`, later `gc`, `list` and `verify` |
| `moxyd_core` | `Core::objects` and `Core::original`: reading the original and `_meta` without `Credentials`, with the check of SHA-256 | `export`. Only `moxyd_cli` calls it |
| `moxyd_core` | `Images::has_variant` | `token url` |
| `moxyd_proxy` | `PING`, the path `/ping` as a public constant | `ping` and the layer of section 6 |
| `tracing-utils` | Later the feature `otel_metrics` | Section 5 |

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
- **`export`:** files are identical to the uploaded ones, with and without encryption. Interrupted and repeated. A damaged object, an unreadable folder or a path that is taken is reported, the others are exported. The test of the unreadable folder is skipped for root, so CI should run as an ordinary user. Modes of files and folders.
- **Secrets:** a search for all secrets, tokens and signatures of the test in the whole output of `serve` at `RUST_LOG=trace`.
- **Telemetry:** a small gRPC server as collector gets logs and traces, also those of the last second, and a request with `traceparent` continues its trace. With a collector that is missing or never answers, requests still work, and the exit takes at most `TELEMETRY_TIMEOUT` longer.

## 10. Later

- `token delete`, together with deletion.
- `gc`, `list` and `verify`, v2.
- A `Dockerfile` and binaries for releases.
- Reloading the config on SIGHUP.
