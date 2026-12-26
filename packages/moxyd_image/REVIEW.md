# moxyd_image review

Date: 2026-12-26. Reviewed against [`SPEC.md`](SPEC.md).

**Result:** all findings are fixed.

**Checked after the fixes:** all 65 tests and the memory test pass, `clippy` and `fmt` are clean. For 12 test images in 3 output formats, results and fingerprints are identical to those before the changes.

| # | Finding | Priority |
|---|---|---|
| 5 | Results are not counted once the job has ended | Done |
| 1 | One image can take all the memory | Done |
| 2 | `MAX_CONFIG_SIDE` is not checked against the formats | Done |
| 3 | Rounding with magic numbers | Done |
| 4 | File formats are parsed with magic numbers | Done |

None of these changes the output, so `PIPELINE_VERSION` stays the same.

## [x] 5. Results are not counted once the job has ended

`src/processor/mod.rs`

**Rule:** a memory permit must not be released before the memory that it stands for. This was true for pixels and buffers, but not for the encoded results: they waited for the caller while their permits were already free. With a storage slower than the encoder, nothing limited them.

| Probe | Limit | Before | After |
|---|---|---|---|
| Many jobs, results not written yet | `max_memory` 64 MiB | 228 MiB after 40 jobs, growing | 48 MiB, then `Busy` |

**Fixed:**

- Every result takes its own part of the permit with it (`Permits::attach`) and returns it with the last copy of its bytes.
- The estimate includes all results: `Encoder::result`, measured in `benches/constants.rs`.
- A result above its estimate takes free memory, or fails with `Busy`. It never waits, that could deadlock.

**Tests:** `results_hold_their_memory_until_they_are_dropped`, `a_slow_reader_stops_new_jobs`, `a_result_above_the_estimate_takes_free_memory_or_fails`, and a job with ten large outputs in `tests/memory.rs`.

**For `moxyd_core`:** write results with a timeout, drop them as soon as they are written, and never start a second image while holding results of the first. Test it with a storage that takes 10 seconds per write and many uploads at once: memory stays below the limit, extra uploads get 503, and everything works again when the storage recovers.

## [x] 1. One image can take all the memory

`src/config/mod.rs`, `Limits`; `src/processor/mod.rs`, `ImageProcessor::new` and `check`

An image may need up to `max_memory`. Such a job waits until all others are done, and because the gate is fair, everything behind it waits too. A few of them keep the service busy, and other users get `Busy`.

**Fix:** add `max_job_memory`, the limit for the estimate of one job.

- An image above it fails with `TooLarge` at once. The message names `max_job_memory`, so that it is clear what to change.
- When absent, it is half of `max_memory`. It is then always valid, and at least two jobs fit.
- `ImageProcessor::new` rejects a value above `max_memory`, or one that is too small for any image.
- Raise the default of `max_memory` to 1 GiB, so that one job still gets 512 MiB. With 256 MiB, a full-size WebP of a 24-megapixel iPhone photo would be rejected: it needs 330 to 375 MiB. Small servers are not affected: with one or two cores `max_jobs` is 1, so only one image is processed at a time.

This limits how much one image can take, not how many large images arrive. Limits per user belong in front of moxyd.

**Tests:**

- an image above `max_job_memory` but below `max_memory` gives `TooLarge`;
- with one job at the limit running, a small image is still processed;
- the default is half of `max_memory`, also when only `max_memory` is set;
- invalid values are rejected.

**Specs:** section 4 of `SPEC.md` (config, `TooLarge`, "With the default `max_memory`", the advice for 48-megapixel photos) and `image_processing` in the root `SPEC.md`.

## [x] 2. `MAX_CONFIG_SIDE` is not checked against the formats

`src/config/mod.rs`

The comment says that every output format can hold this side, but nothing checks it. A new format with a smaller limit would make a valid config fail on every image.

**Fix:** a test over all formats:

```rust
#[test]
fn every_format_can_hold_the_largest_side() {
    let smallest = OutputFormat::ALL.map(|format| encoder(format).max_side());
    assert_eq!(smallest.into_iter().min(), Some(MAX_CONFIG_SIDE));
}
```

`assert_eq!` rather than `>=`: it also shows when the limit could be raised.

Add a second test that `max_side` itself is right: encode `max_side`×1 and 1×`max_side` in every format and read the size back. This works today for all three. JPEG and WebP refuse one pixel more, PNG does not: its 65535 is our own choice, so say that in a comment.

## [x] 3. Rounding with magic numbers

`src/formats/common.rs`, `narrow`: `((u32::from(value) * 255 + 32767) / 65535) as u8`

The formula is correct: it scales 0–65535 to 0–255, and adding half of the divisor rounds to the nearest value. Nothing in the code says so. The same trick is in three more places: `divide_by_alpha` in `heic.rs`, `flatten.rs`, and `scale` in `config/mod.rs`.

**Fix:** one helper and named limits:

```rust
/// `a / b`, rounded to the nearest whole number.
pub fn div_round(a: u32, b: u32) -> u32 {
    (a + b / 2) / b
}

const MAX_8: u32 = u8::MAX as u32;
const MAX_16: u32 = u16::MAX as u32;

div_round(u32::from(value) * MAX_8, MAX_16) as u8
```

`scale` works in `u64`; it needs its own version or a generic helper. For `narrow` and `flatten` the results were compared for every possible input and are identical.

## [x] 4. File formats are parsed with magic numbers

`src/formats/gif.rs`, `Layout::read`, and the same in `jpeg.rs` and `webp.rs`

Offsets and markers are written as bare numbers, so the code can be checked only with the format specification at hand.

**Fix for GIF:** link the GIF89a specification and name the values:

| Value | Meaning |
|---|---|
| `6`, `8` | Width and height of the screen, after the 6-byte signature |
| `10` | Flags of the screen |
| `13` | End of the header, the global colour table or the first block follows |
| `0x80` | Flag: there is a global colour table |
| `3 << ((flags & 7) + 1)` | Its size: 2^(n+1) colours of 3 bytes |
| `0x21` | Start of an extension |
| `0x2c` | Start of a picture; left, top, width and height follow, 2 bytes each |

**Others:**

- `jpeg.rs`: name the markers as `EOI` already is: `SOS` (`0xda`), `DHT`, `JPG` and `DAC` (`0xc4`, `0xc8`, `0xcc`), the SOF range. Explain `marker & 3 == 2` (progressive).
- `webp.rs`: name `0x3fff` (a side has 14 bits) and use one constant for 16383 in `max_side`. Say what the skipped 6 bytes of `VP8 ` and 1 byte of `VP8L` are.
- `heic.rs` is mostly explained. Missing: `22` in `largest_picture` (fixed part of `hvcC`), and `96`, `88` and `8` in `picture_size` (profile and level fields).

## Done

Findings of the first review, 2026-12-25:

- [x] **Slow clients could block the queue.** Reading the input is limited by `queue_timeout`. `moxyd_core` still has to pass only complete data, never the body of a client request.
- [x] **A codec update could go unnoticed.** Crates that affect the output are pinned with `=`.
- [x] **`panic = "abort"` would break the crate.** It no longer compiles with it.
- [x] **Opaque RGBA reserved too much memory.** Unused memory is returned after decoding.
- [x] **Reading the input briefly doubled it.** Chunks are freed while they are copied.
- [x] **Memory constants in the spec were outdated.**

Also from that review: about 290,000 damaged files of every format except GIF caused no crash and no hang, and colours of the iPhone photo match LittleCMS (mean difference 0.2 of 255). This was not repeated.

## Speed

From `benches/speed.rs` on a MacBook Pro (arm64), 12-megapixel JPEG:

| Job | Time |
|---|---|
| Preview, 512 px | 70 ms |
| Four variants | 0.50 s |
| Full size, WebP | 0.73 s, of which 0.71 s is WebP encoding |

- Decoding the 24-megapixel iPhone photo takes 0.5 s, and 1.5 s on a 2-core cloud machine.
- 8 jobs on all cores are 3–4.5 times faster than on one thread.
- Only the WebP encoder is worth optimizing.
