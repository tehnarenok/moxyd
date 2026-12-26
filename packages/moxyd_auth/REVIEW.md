# moxyd_auth review

Date: 2026-12-26, third round. Reviewed against [`SPEC.md`](SPEC.md) and by reading the code.

**Result:** the second round is fixed correctly, and no way was found to forge, change or extend access without a secret. All findings of the third round are fixed: a shorter payload, which was decided after the second round, and two small points.

**Checked after the fixes:** all tests pass, 60 with `serde`, 55 without, 4 in `moxyd_types`, and 33 of `moxyd_storage` on the filesystem. `clippy` and `fmt` are clean. The new tokens match. S3 was not run again, `moxyd_storage` did not change.

**Checked before the fixes:**

- All tests pass: 59 with `serde`, 54 without, 4 in `moxyd_types`, and all 33 of `moxyd_storage` on the filesystem and on S3. `clippy` and `fmt` are clean.
- Tokens made in Python, valid and invalid: wrong and future versions, changed key id and times, extra parts, `null`, the exact limit of clock skew. All are handled as specified, except point 11.
- 213 small changes to the new code: the tests catch 133 of the 137 that compile. The other 4 are harmless: `Debug` output and two limits off by one.

| # | Finding | Priority |
|---|---|---|
| 9 | Areas as arrays instead of objects | Done |
| 10 | `Day` looks like a day of the month | Done |
| 11 | `type` is also accepted as an object | Done |

## [x] 9. Areas as arrays instead of objects

`src/token/payload.rs`

An area always has the same three parts, in the order of the URL. Their names do not have to be in every token:

```json
{"read":[["my-bucket","users","123"]]}
{"write":{"to":["my-bucket","users","123"],"type":"images","max_size":1048576}}
{"delete":["my-bucket","users","123"]}
```

| Array | Type |
|---|---|
| `["my-bucket"]` | `Scope::NoTenant` |
| `["my-bucket","*"]` | `Scope::Any` |
| `["my-bucket","users"]` | `Param::None` |
| `["my-bucket","users","123"]` | `Param::Exact` |
| `["my-bucket","users","*"]` | `Param::Any` |

| | Objects | Arrays |
|---|---|---|
| Token for one user | 165 characters | 130 |
| Grants with UUID values in a cookie | 31 | 45 |

- Only areas become arrays. The settings of an upload keep their names: `["…","images",1048576]` could not be read without the spec.
- Still `Malformed`: an empty array, more than 3 parts, `null` or a number inside, `*` next to a value, `*` in `write` and `delete`, invalid names, the old form with objects.
- The version stays `v1`, because nothing uses it yet.

**Code:** an area is `Vec<String>`, matched as a slice. The struct `Area`, the repeated fields in `Write`, and `not_null` for tenant and value are no longer needed. `Object` stays for `Write`, otherwise it could also be an array. A prototype works and is about 35 lines shorter.

**Tests:** rewrite the tests in `payload.rs`, the contents in `signed_but_unusual_contents`, and the limit in `read_token_fits_into_a_cookie` (45). A value `*` or with a slash passed as `Param::Exact` must still fail in `Signer`.

**New tokens** for `testdata/vectors.json`, computed in Python and accepted by the prototype. Keys and signed URLs do not change:

```
v1.backend-1.1798189200.1798192800.eyJyZWFkIjpbWyJteS1idWNrZXQiLCJ1c2VycyIsIjEyMyJdXX0.DSJ1hgs1WqrNebXmAIAfTPLcavrpsrEyx0VNPs4_5c0

v1.backend-1.1798189200.1798192800.eyJ3cml0ZSI6eyJ0byI6WyJteS1idWNrZXQiLCJ1c2VycyIsIjEyMyJdLCJ0eXBlIjoiaW1hZ2VzIiwibWF4X3NpemUiOjEwNDg1NzZ9fQ.cYdTUyDtsR6otyecmElIoFJKISYYvdhsfzWYQJluNG4

v1.backend-1.1798189200.1798192800.eyJkZWxldGUiOlsibXktYnVja2V0IiwidXNlcnMiLCIxMjMiXX0.oRe5iRpgRoxCeLokwykeVQ4j3NiC4luKkGTAdx9-I08
```

**Specs:** root `SPEC.md`, section 6, "Token format": examples, table, list of invalid payloads. `SPEC.md` here: 45 instead of 31 grants, the vectors, the tests of tokens.

## [x] 10. `Day` looks like a day of the month

`src/keys/mod.rs`, `Secret::day_key`

`hmac(key, day.number())` reads as if only the day went into the key, and the same key would come back every month. It does not: the number counts all days since 1970-01-01, so month and year are in it and it never repeats.

| Date | Number | Key starts with |
|---|---|---|
| 2026-12-25 | 20812 | `80edd13605e4` |
| 2027-01-25 | 20843 | `2c770755d5f9` |
| 2027-12-25 | 21177 | `cf4cf295bb17` |

(secret: 32 bytes of `01`)

An old token does not work again either: its exact time of issue and expiry are signed.

**Fix:** rename `Day` to `UnixDay`, and say in `day_key` why it never repeats. No change of the format.

**Test:** the same day of the next month and of the next year gives other keys.

## [x] 11. `type` is also accepted as an object

`src/token/payload.rs`

`"type":{"images":null}` is accepted like `"type":"images"`, because `serde` reads an enum both ways. It gives no access that was not signed, but the spec says that everything else is invalid, and an SDK could come to depend on it.

**Fix:** read `type` as a string and compare it. **Test:** this form is `Malformed`.

## Done

Second round, fixed and checked:

- [x] **5. Token as text with JSON, without protobuf.** The version is read first; version, key id and times are signed.
- [x] **6. Unix days instead of `YYYYMMDD`.**
- [x] **7. Types and checks were copied from `moxyd_storage`.** They are in `moxyd_types` now. Paths in the storage did not change.
- [x] **8. `Param::Any` did not cover a tenant without a parameter.**

First round:

- [x] **1. A signed URL could be checked against another object.**
- [x] **2. Two keys with the same secret shared their rights.**
- [x] **3. A secret in the wrong field got into the log.**
- [x] **4. Rules that never match were accepted.**

## Notes for `moxyd_proxy`

- Log the error with the key id, answer only 401.
- Parse the request path once into `ObjectPath` and use it for the token, for the signature and for the storage key.
- `WriteAccess::max_size()` is `None` for "no limit". Always call `allows` first.
