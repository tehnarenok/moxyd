# moxyd_config review

Date: 2026-12-26. Reviewed against [`SPEC.md`](SPEC.md), by reading the code and by trying broken configs. Covers all changes that came with this crate, also in the other crates, except for the specs of `moxyd_core` and `moxyd_proxy`.

**Result:** ready to commit. Two small points about the text of errors are open, neither blocks.

**After the review:** both points are fixed, each with a test.

**Checked:**

- All 189 tests of the workspace that ran pass. `clippy` and `fmt` are clean, and every crate compiles on its own.
- Secrets: a variable in place of every value of the full example, also with secrets that look like messages of `serde`. `Config::parse` never shows one.
- The text of about 100 errors for typical mistakes, read one by one.
- Not run: the memory test of `moxyd_image`, and `moxyd_storage` on S3.

| # | Finding | Priority |
|---|---|---|
| 1 | A number that is too large gets a wrong reason | Done |
| 2 | Three settings with a variable give no reason | Done |

## [x] 1. A number that is too large gets a wrong reason

`src/raw/mod.rs`, `explain`

All types of numbers except `u8` become "a non-negative whole number". For a value above the limit of the type this is wrong, because it is one:

| Config | Error |
|---|---|
| `width: 5000000000` | ``invalid value: integer `5000000000`, expected a non-negative whole number`` |
| `active_key: 4294967296` | `invalid value, expected a non-negative whole number` |

The second one is worse: the value is hidden, so nothing in the error points to its size.

**Fix:** name the range for `u32`: `a whole number from 0 to 4294967295`. `u64` and `usize` can stay, nobody reaches their limit by mistake.

**Test:** both rows with their exact text. The tests that contain the old text for a `u32`, such as `active_key: one`, must be changed.

## [x] 2. Three settings with a variable give no reason

`src/raw/mod.rs`, `explain` and `REASONS`

| Config | Error |
|---|---|
| `server.listen: ${PORT}`, set to `8080` | `invalid value` |
| `background: ${COLOR}`, set to `white` | `invalid value` |
| `aspect: ${ASPECT}`, set to `16/9` | `invalid value` |

`listen` matters most, because a port without an address is an easy mistake. Without a variable the reason is there for the other two, but for `listen` it is only `invalid socket address syntax`.

The messages of `background` and `aspect` quote the value, so they are rightly hidden as a whole. **Do not** take a part of them.

**Fix:** a fixed text for each, which contains nothing of the value:

| Setting | Text |
|---|---|
| `listen` | ``expected an address such as `0.0.0.0:8080` ``, also without a variable |
| `background` | ``expected `#rrggbb` or `transparent` `` |
| `aspect` | ``expected proportions such as `16:9` `` |

- For `listen`, a function for `deserialize_with` that fails with `invalid_value` is enough. `explain` then does the rest.
- For the other two, choose the text by the start of the message: `` invalid image config: `background` must be `` and `` invalid image config: `aspect` must look like ``.

**Tests:** the three rows with their exact text. `hidden_values_have_a_reason` expects only `invalid value` for `background` and must be changed. `secrets_that_look_like_messages_are_never_shown` must still pass.

## Fixed

Found in earlier rounds, fixed and checked.

**Checks**

- [x] A `public_url` could hide objects of another bucket, which showed only at an upload.
- [x] Settings that contradict themselves were accepted: `require_tenant` without tenants, images that nobody can read, an empty `files.allow`.
- [x] An IPv6 origin in a form that browsers never send was accepted.

**Errors**

- [x] A secret in the wrong setting was shown, for example `active_key: ${MOXYD_KEY_1}`.
- [x] After that fix, hidden values had no reason at all. Now only the value is removed.
- [x] Names of Rust types, such as `struct Cors` and `u8`.
- [x] The line of a syntax error was shown twice.

**Code, specs and tests**

- [x] `DENIED_PREFIXES` was a `LazyLock<HashSet>` for one word.
- [x] `moxyd_core/src/config/images.rs` was not in git.
- [x] The graph of crates, the order of the steps and the rules about secrets in the specs did not match the code.
- [x] `moxyd_image` had a test for `#[serde(flatten)]`, which the spec forbids.
- [x] `cargo test -p moxyd_types` skipped the tests of `units`.

**Decided to keep:** `Storage::new` shows the `path` of a folder that does not exist, even if it comes from a variable. The error could not be understood without it. See section 6 of the spec.
