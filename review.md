# Review: `moxyd_cli`

Date: 2026-12-27, third pass. Scope: uncommitted changes on top of `467e9d9`, checked against `packages/moxyd_cli/SPEC.md` and the root `SPEC.md`.

**Result:** the code follows the updated specs. Four things are open: item 1 should be fixed before merging, items 2–4 are minor.

**Status after the fixes:** items 2–4 are fixed. Item 1 is open: it waits for the change in `tracing-utils`, whose latest commit is still the pinned one.

"Reproduced" means seen with the built binary on Linux with a filesystem storage.

## Open

### 1. Empty environment variables break `serve`

Reproduced. Empty variables are common with docker-compose, for example `${VAR:-}`.

- `OTEL_EXPORTER_OTLP_ENDPOINT=`: `serve` does not start, exit code 2, `cannot set up telemetry: invalid URI`.
- `STDOUT_LOGS_FILTER=` with `RUST_LOG=info`: all `info` logs are missing, including `moxyd is ready`.

Cause: `is_set` in `moxyd_cli/src/telemetry/mod.rs` treats an empty variable as not set, but `tracing-utils` treats it as set.

In `tracing-utils` (`crates/tracing`), treat an empty variable like a missing one, so that the fallback is used:

- [ ] `src/init/mod.rs:42-43`: `OTEL_EXPORTER_OTLP_LOGS_ENDPOINT`, then `OTEL_EXPORTER_OTLP_ENDPOINT`.
- [ ] `src/init/mod.rs:96-97`: `OTEL_EXPORTER_OTLP_TRACES_ENDPOINT`, then `OTEL_EXPORTER_OTLP_ENDPOINT`.
- [ ] `src/init/mod.rs:159`: `OTEL_SERVICE_NAME`. `moxyd` is not affected, because it sets the name itself then.
- [ ] `src/init/presets.rs:45-48`: the variable of one output, then `RUST_LOG`.

Then in `moxyd_cli`:

- [ ] `Cargo.toml:33`: the new `rev`, and update `Cargo.lock`. If the versions of `opentelemetry` and `tracing-opentelemetry` changed there, change them here too, otherwise `traceparent` is silently ignored.
- [ ] `tests/suite/telemetry.rs`: a test for each of the two cases above. The first one also with an empty `…_LOGS_ENDPOINT` and `…_TRACES_ENDPOINT`.
- [ ] `SPEC.md`, section 4: say that an empty variable is the same as a missing one.

### 2. `export`: a file and a folder can need the same path

`packages/moxyd_cli/src/commands/export.rs:147-153`. Reproduced.

Objects without a tenant are now in `<dir>/images` and `<dir>/files`. A tenant called `images` or `files` has its folder in the same place. If a value of this tenant is equal to the name of an exported file, such as `<id>.jpg`, the export stops with `Not a directory`. In the test, 1 of 5 objects was exported, and a second run into another folder stopped at the same place.

This is very unlikely: it needs such a tenant, a `pattern` that allows the value, and the id of an existing object as the value. But one object should not stop the whole export.

- [x] If `<dir>` is a folder, count a path that is taken by a file or a folder as a failure of this object, and go on. The errors are `NotADirectory`, `AlreadyExists` and `IsADirectory`, from creating the folder or from the rename. Problems with `<dir>` itself must still stop at once, the test `mistakes` checks that.
- [x] A test with a tenant `images` and such a value: the other objects are exported, the exit code is 1.
- [x] `SPEC.md`, section 3: one sentence about it.

Alternative: change nothing in the code, and only describe the limit in the spec.

### 3. The test `unreadable_folder` checks nothing as root

`packages/moxyd_cli/tests/suite/export.rs:123-128`.

root can read every folder, so the test returns early and still counts as passed. If CI runs in a container as root, going on after an unreadable folder is never tested. As an ordinary user the test passes, this was checked.

- [x] Run the tests in CI as an ordinary user, or at least print that the test was skipped. It prints that now. There is no CI yet, the spec says to run it as an ordinary user.

### 4. A comment is too long

`packages/moxyd_storage/src/storage/mod.rs:189`.

- [x] Wrap the line. `cargo fmt` does not do it for comments.

## Done

Checked in the code and with the tests:

- **`no_tenant` in issuer rules:** `RuleTenant` is gone, and `_default` has no special meaning in the config.
- **No internal names for users:** `config check` prints `-`, `export` writes objects without a tenant to `<dir>/images` and `<dir>/files`, and messages say "metadata". Paths in errors of the storage are allowed by the root spec.
- **`export`:** files have the mode `0600` and new folders `0700`. An unreadable folder is reported, and the others are exported.
- **`token url`:** refuses unknown variants and formats, and `_orig` without `serve_orig`.
- **`ping`:** exits with 1 for an invalid config, and the spec says so.
- **stderr:** colors only in a terminal.
- **Test `filters`:** waits for `/ping` instead of sleeping.

## Decisions

Confirmed on 2026-12-27:

- The copyright line in `LICENSE`.
- `moxyd ping` as a new command in the root spec.
- `moxyd token delete` in v2.
- Errors of the storage may contain the path of a file.

`export --tenant _default` stays an error, because `_default` is an internal name. Objects without a tenant can only be exported with the whole bucket. If they are needed alone, that takes a new option.

## What was checked

- On Linux, the tests of all crates except `moxyd_image` pass. The tests of `export` also pass as an ordinary user.
- `cargo clippy --all-targets` for the same crates and `cargo fmt --all --check` report nothing.
- **Not checked:** a real S3 storage, macOS, and the tests of `moxyd_image`.
