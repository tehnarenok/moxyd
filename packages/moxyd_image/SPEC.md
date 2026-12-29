# moxyd_image specification

Turns one image into one or more new images. It reads the source from a stream and returns the results as streams.

The entry point is `ImageProcessor`. It is created once at startup and owns the queue and the limits. Callers only hand it an image and a list of outputs; waiting for memory and CPU happens inside.

| In scope | Out of scope |
|---|---|
| Detecting the format, reading the dimensions | Storage, paths, HTTP, `Accept` |
| Decoding, resizing, cropping, encoding | Choosing formats for a source, `sync` / `lazy` modes: `moxyd_core` |
| Limits on memory and parallel jobs | Sharing one generation between requests |
| Fingerprint of a transformation | File names of variants |

The crate is pure Rust, with no C dependencies. Formats and codecs are listed in the root [`SPEC.md`](../../SPEC.md), section 5.

## 1. Transformation

```yaml
card:
  width: 800
  aspect: "16:9"         # quoted: some YAML parsers read 16:9 as a number
  fit: cover             # cover (default) | pad | inside
  position: center       # which part to keep or where to place the image
  background: "#ffffff"  # default
  enlarge: false         # default
  quality: { webp: 70 }  # overrides the bucket
```

### Size

| Given | Box |
|---|---|
| `width` and `height` | Exactly this size |
| One of them and `aspect` | The missing side is calculated from `aspect` |
| One of them | No box. The other side follows the proportions of the source |
| Neither | No box. The size does not change |

`fit` says how the image is placed in the box:

| `fit` | Result |
|---|---|
| `cover` | Fills the box, the excess is cropped |
| `pad` | Fits into the box, the rest is filled with `background` |
| `inside` | Fits into the box, the result may be smaller than the box |

Examples for a 4000×3000 source:

| Config | Result |
|---|---|
| `800×800, cover` | 800×800, cropped |
| `800×800, pad` | 800×800, image 800×600 |
| `800×800, inside` | 800×600 |
| `width: 800` | 800×600 |
| `height: 800` | 1067×800 |
| `width: 800, aspect: 16:9` | 800×450, cropped |
| `height: 800, aspect: 1:1` | 800×800, cropped |

- Proportions are never distorted. Sides are rounded to the nearest pixel, at least 1.
- `position` is `center`, `top`, `bottom`, `left`, `right`, `top_left`, `top_right`, `bottom_left` or `bottom_right`. It applies to `cover` and `pad`.

### Small sources

With `enlarge: false` the image is never scaled up:

- `cover` returns the largest crop with the proportions of the box. A 300×300 source with `800×450` gives 300×169.
- `pad` still returns the exact size, with wider margins.
- `inside` and a single side return the source size.

### Original size

Without `width` and `height` the image keeps its size. It is still decoded and encoded again: the format can change, metadata is removed, orientation is applied, colours become sRGB, and later a watermark can be added.

```yaml
optimized:
  quality: { webp: 85, jpeg: 88 }
```

- The usual use is a clean public version while `serve_orig` is off.
- Encoding again loses a little quality, so set `quality` higher than for previews. If the source is already strongly compressed, the result can be larger than the source.
- It needs more time and much more memory than previews, see section 4.

### Background

`background` is `#rrggbb` or `transparent`. It fills the margins of `pad`, and replaces transparency when the output is JPEG. PNG and WebP keep the transparency of the source. `transparent` becomes white in JPEG.

### Quality

Set per output format, from 1 to 100. PNG is lossless and has no quality. The first value found is used:

1. the variant;
2. the bucket, `images.quality`;
3. the default: JPEG 80, WebP 75.

The same number means different things in different formats, so there is no common setting.

### Invalid settings

These are config errors: `aspect` or `enlarge` without `width` and `height`; all of `width`, `height` and `aspect`; `fit` or `position` without a box; `position` with `inside`; a side of 0 or above 16383; quality for PNG. With tiles (section 5) also `aspect`, `enlarge`, `fit` and `position`, and a tile with a side below 128 or above 1024.

## 2. Processing order

The order is fixed:

1. detect the format and read the dimensions;
2. check the limits;
3. decode, first frame only;
4. apply EXIF orientation;
5. convert to 8-bit sRGB using the embedded profile;
6. crop and resize (Lanczos3, with premultiplied alpha);
7. *watermark, later;*
8. add the margins of `pad`;
9. replace transparency, if the output is JPEG;
10. encode without metadata, or cut into tiles and encode them, section 5.

After step 5, an alpha channel without a single transparent pixel is removed: many PNG files have one, and encoding it needs much more time and memory.

Steps 1–5 run once per source. Outputs that differ only in format or quality also share steps 6–8.

`width` and `height` refer to the image after step 4. A watermark is placed on the picture, not on the margins.

## 3. API

```rust
/// Recognises the format by its first bytes. Never fails, never waits.
pub fn detect(head: &[u8]) -> Option<SourceFormat>;

/// Reads the header only. Dimensions are after EXIF orientation.
pub fn probe(data: &[u8]) -> Result<ImageInfo>;

/// The same for a TIFF that is not in memory. Never reads by itself. `parts` are
/// pieces of the file and where they start.
pub fn probe_parts(size: u64, parts: &[(u64, Bytes)]) -> Result<Probe>;

pub enum Probe {
    Done(ImageInfo),
    /// Read 64 KiB from here and ask again.
    Missing(u64),
}

/// Size of the result, or `TooLarge` if the format cannot hold it. No decoding.
pub fn plan(source: &ImageInfo, output: &Output) -> Result<(u32, u32)>;

/// Changes when the result may change. Used in variant file names.
pub fn fingerprint(output: &Output) -> String;

impl ImageProcessor {
    pub fn new(limits: Limits) -> Result<Self>;

    /// Whether this output can be made: the format can hold its size, and it
    /// stays within `max_job_memory`. No decoding, no waiting.
    pub fn fits(&self, source: &ImageInfo, output: &Output) -> bool;

    /// Queues the image and resolves once the source is checked and decoded.
    pub async fn process<S>(&self, input: S, job: Job) -> Result<Processed>
    where
        S: Stream<Item = Result<Bytes, BoxError>> + Send;

    /// Waits for a place in the queue, first come, first served.
    pub async fn place(&self) -> Result<Place>;
    /// Like `process`, but with a place that the caller already has.
    pub async fn process_at<S>(&self, place: Place, input: S, job: Job) -> Result<Processed>
    where
        S: Stream<Item = Result<Bytes, BoxError>> + Send;
}

pub struct Job {
    pub outputs: Vec<Output>,
    pub max_pixels: u64,          // limit of the bucket
}

pub struct Output {
    pub transform: TransformConfig,
    pub format: OutputFormat,     // Jpeg | Png | Webp
    pub quality: Option<u8>,      // resolved by the caller, None for PNG
    pub tiles: Option<u32>,       // side of a tile. The result is then the file of section 5
}

pub struct ImageInfo {
    pub format: SourceFormat,     // Jpeg | Png | Gif | Webp | Heic | Tiff
    pub width: u32,
    pub height: u32,
    pub alpha: bool,              // may be transparent, according to the header
    pub decode_memory: u64,       // estimate for decoding and turning, see section 4
}

pub struct Processed {
    pub source: ImageInfo,
    /// Yields each result as soon as it is ready.
    pub images: BoxStream<'static, Result<ProcessedImage>>,
}

pub struct ProcessedImage {
    pub index: usize,             // position in `outputs`
    pub width: u32,
    pub height: u32,
    pub size: u64,
    pub body: BoxStream<'static, Result<Bytes>>,
}
```

- `ImageProcessor` is cheap to clone, and all clones share one queue. Create it **once** per process, otherwise the limits do not hold.
- `TransformConfig` holds the settings of section 1. It is deserialized from the config and validated. `mode` and `formats` of a variant belong to `moxyd_core`.
- If one output fails, the others are still returned. This includes outputs that are too large, see section 4.
- `probe_parts` gives up after 16 parts with `InvalidImage`. Real files need one or two.
- An empty `outputs` is an error. For dimensions alone, use `probe`.

**Streams are only the interface.** Image formats cannot be resized piece by piece here, so the crate holds the whole source, the decoded pixels and the encoded results in memory. The limits below keep this under control.

**Fingerprint.** The first 8 hex digits of SHA-256 over the pipeline version and all effective settings in a fixed order. The pipeline version is a constant, raised whenever a codec or the processing changes the output. Crates that affect the output are pinned to exact versions, so that an update is always a decision. A new optional setting must not change the fingerprint while it is unused, as `tiles`.

## 4. Limits

```yaml
image_processing:
  max_jobs: 4            # threads for images, so also images at once, default: CPU cores - 1, at least 1
  max_job_threads: 2     # threads of one image, if they are free, default: half of max_jobs, rounded up
  max_memory: 1GiB       # estimated memory of these images
  max_job_memory: 512MiB # estimated memory of one image, default: half of max_memory
  max_queue: 16          # images admitted at once, running or waiting
  queue_timeout: 30s
```

These are shared by the whole process. `max_size` and `max_pixels` are set per bucket: the caller enforces `max_size` before passing the data and passes `max_pixels` in `Job`.

A job goes through three gates, always in this order:

| Gate | Protects | When full |
|---|---|---|
| 1. Queue | Memory for source files that are waiting | `Busy` at once. `place` waits instead |
| 2. Memory | Memory for decoded pixels | Waits |
| 3. Jobs | CPU | Waits |

```
queue -> read input -> probe, check limits -> memory -> image thread
```

- `place` has no time limit of its own. It is for callers that hold nothing while they wait, and read the source only when they have the place.
- The fixed order prevents deadlocks: a job that holds memory waits only for a job slot, and those are always released.
- Reading the input takes at most `queue_timeout`, then the job fails with `Input`. A job holds its place in the queue while reading, so callers pass complete data, never the body of a client request.
- Waiting for gates 2 and 3 takes at most `queue_timeout` in total, then the job fails with `Busy`.
- The memory gate is fair. A large image is not overtaken forever by small ones.
- No job takes more than `max_job_memory`, see below. Otherwise one large image could take all the memory, and because the gate is fair, everything behind it would wait too. With the default, at least two images fit.
- `max_job_memory` limits how much one image can take, not how many large images arrive. Limits per user belong in front of moxyd.
- Source files are not part of `max_memory`. Their worst case is `max_queue` × `max_size`, 320 MiB with the defaults and a 20 MiB `max_size`.
- After decoding, a job returns the memory that it no longer needs, so that the next one can start earlier.
- **A memory permit is never released before the memory that it stands for.** Every result keeps its own part of the permit until the last copy of its bytes is dropped. If the caller writes to a slow storage, new images wait and then fail with `Busy`, and the memory does not grow.
- A result can be larger than its estimate, for example for noise. It then takes more memory if some is free, without waiting. If not, this output fails with `Busy`.
- The caller therefore writes results with a timeout, drops them at once, and does not start another image while it holds unread results.
- The other permits move into the image thread with the job and are released when the work really ends. If the caller goes away, a waiting job is dropped, and a running one stops before its next output.

**Memory estimate**, known before decoding:

```
C    = 3 bytes per pixel, or 4 if the source may be transparent
held = source pixels × C

estimate = max of
    source pixels × D                      decoding
    held × 2                               only if rotated by 90 degrees
    held + the largest output + all results
                                           transforming and encoding

output = result pixels × (C + E), or × E if no step has to create a new image
result = result pixels × R + 2 KiB

plus 2 MiB for fixed buffers
```

| Decoder | D, bytes per pixel |
|---|---|
| JPEG | 4. Progressive files also keep all coefficients: 2.2 per sample, so 3.3 more for 4:2:0 |
| HEIC | 7 |
| PNG, 8-bit | 4, with transparency 5 |
| PNG, 16-bit | 10, with transparency 12; gray 5.5 and 9 |
| GIF | 4.4 |
| WebP | 5.5, with transparency 11.6, lossless 7.7, animated 13.2 |
| TIFF | C, plus the largest strip if it cannot be decoded right into the image: 16 bits, CMYK, JPEG |

| Encoder | E, bytes per pixel |
|---|---|
| JPEG | 1, above quality 90: 2.9 |
| PNG | 10 |
| WebP, quality up to 75 | 11 |
| WebP, quality up to 85 | 13 |
| WebP, quality up to 90 | 15 |
| WebP, quality above 90 | 26 |
| WebP with transparency | 24, up to 4 megapixels 63 |

| Result | R, bytes per pixel |
|---|---|
| JPEG | 0.55, above quality 90: 1.5 |
| PNG | 3, with transparency 4 |
| WebP | 0.4, above quality 90: 0.75 |

These are the highest values measured on real photos plus 10%. Benchmarks repeat the measurement, and the memory test keeps the constants correct (section 10). D also takes into account sizes inside the file that differ from the size of the image, such as HEIC tiles, so a damaged file cannot make a decoder allocate much more than was estimated.

An output with tiles has its own formula, because the image is cut and not copied:

```
output = result pixels × C / 4 + threads × tile² × (C + E)
         and result pixels × C, if the image has to be resized first
result = result pixels × 4/3 × R + 16 KiB
```

So the largest image for tiles depends on `max_job_memory`:

| | 512 MiB, default | 2 GiB |
|---|---|---|
| JPEG, PNG, TIFF, 8-bit without transparency | about 120 megapixels | about 490 |
| HEIC | about 75 | about 300 |

**Too large for `max_job_memory`.** One heavy output does not stop the others:

1. If the source has more than `max_pixels`, or decoding it does not fit, the whole job fails with `TooLarge`.
2. An output that does not fit even alone gets its own `TooLarge`. The same goes for a side that the format cannot hold.
3. If the others do not fit together, because all results stay in memory, the ones with the largest estimate, not counting the decoding, are left out until the rest fits. They get `TooLarge` too, although each of them would work in a job of its own.
4. If no output is left, the job fails with `TooLarge` without decoding.

`fits` answers steps 1 and 2 for one output, with the same formula, except for `max_pixels`, which belongs to the bucket. It knows only `ImageInfo`. The memory of decoding depends on details of the file, such as progressive JPEG or 16-bit PNG, so `probe` puts it into `ImageInfo::decode_memory`. A caller that stores `ImageInfo` can ask `fits` later without the file.

Example with the defaults, a 48-megapixel iPhone photo in its original size: WebP at quality 85 needs about 800 MB and does not fit, JPEG needs about 220 MB and does.

**The estimate is not a hard limit.** WebP needs more memory the more detail an image has. The constants cover real photos, but pure noise needs 21 bytes per pixel at quality 75 and 28 at quality 90. A hostile image can use about twice its estimate. Give the container about 2 × `max_memory` plus 0.5–1 GiB for source files and the server itself, 3 GiB with the defaults. A real limit needs separate processes, see [`PROCESSES_SPEC.md`](PROCESSES_SPEC.md).

With the default `max_job_memory`:

- a small variant of a 50-megapixel JPEG needs about 200 MB, or 300 MB if the photo is rotated;
- a full-size WebP at quality 85 works up to about 32 megapixels, or 18 with transparency. A 24-megapixel iPhone photo needs about 400 MB, a 48-megapixel one about 800 MB and is rejected. Set `max_job_memory: 768MiB` for those.

### Threads

Decoding, resizing and encoding never run on Tokio threads, neither on its workers nor in its blocking pool:

- `ImageProcessor` owns `max_jobs` dedicated threads named `moxyd-image-N`. They take jobs from the queue, so they are gate 3.
- They run with lowered priority (nice 10 on Linux, a lower QoS class on macOS), so that the web server gets the CPU first. If the priority cannot be set, a warning is logged and work continues.
- **One image can use more than one thread**, up to `max_job_threads`. The tiles of a HEIC, the rows of a WebP and the tiles of an output are made at the same time. The other steps take little time or cannot be divided, and stay on one thread.
  - The job borrows the other threads from gate 3, together with the memory that they need, before decoding and before each output, and returns them right after it. It takes only what is free now and never waits. So all images together never use more than `max_jobs` threads, and when many images wait, each of them gets one.
  - The result is the same for every number of threads, so the pipeline version does not depend on it.
  - With `max_jobs: 1`, which is the default for one or two cores, nothing can be borrowed.
- Codecs get the number of threads and must not start more, otherwise `max_jobs` means nothing; `rayon` features stay off. **One exception:** `zune-heic` decodes a HEIC without tiles on all cores if the file allows it, and has no setting for that. Phones save tiles, so it concerns files from programs such as ImageMagick.
- Borrowed threads are started by the codec. On Linux they have the same low priority, on macOS the normal one.
- The thread catches a codec panic and takes the next job.
- Dropping the last `ImageProcessor` lets running jobs finish and stops the threads.

The blocking pool is avoided because it has no priorities and is shared with filesystem calls.

## 5. Tiles

One output, several sizes of the image, each cut into squares of `tiles` pixels. The levels and the addresses of tiles are in the [root spec](../../SPEC.md#5-images).

`max_zoom` is the smallest number for which `ceil(width / 2^max_zoom)` and `ceil(height / 2^max_zoom)` are not above `tiles`. Level `z` has the sides `ceil(side / 2^(max_zoom - z))`.

**Making them**

1. Cut the image into tiles and encode them, on all threads that the job can borrow.
2. Halve the image: every pixel is the average of 2×2, sides are rounded up.
3. Repeat until level 0 is done, then put the file together.

- Every tile is encoded on one thread, so the bytes do not depend on the number of threads.
- Only the current level and the next one are in memory.
- The limits of a format, such as 16383 pixels per side for WebP, apply to a tile and not to the image. A panorama of 30000×5000 works.

**All tiles are in one file.** Nothing can be added to a file on S3, so it is written once. Making single tiles would save nothing: for one tile the whole image has to be decoded.

```
"TILE" | version u8 = 1 | format u8 | tile size u16 | width u32 | height u32
offsets   u32 each: where every tile starts, and where the last one ends
tiles     level 0 first, every level row by row
```

- Numbers are big-endian. `format` is 1 for JPEG, 2 for PNG, 3 for WebP. `width` and `height` are those of the largest level.
- The number of tiles follows from the first 16 bytes. So the place of an offset can be calculated.
- `offsets` start from the beginning of the file. They must grow and end with its size, otherwise the file is damaged.
- A file above 4 GiB is `TooLarge`.
- The small levels come first, because a viewer starts with them: the first 64 KiB have the index and often the first tiles. The index of a photo with 4284×5712 pixels has 628 bytes, and 64 KiB are enough for 16 000 tiles, about 3 gigapixels.

`TileIndex` reads and writes the index, and says where a tile is. `Tiles` calculates the levels without a file.

**Measured** with a 24-megapixel photo from an iPhone, WebP at quality 75:

| | One WebP | Tiles of 512 |
|---|---|---|
| Size | 2.9 MB | 4.3 MB, 152 tiles of about 25 KB |
| Encoding, one thread | 3.9 s | 6.7 s |
| Encoding, two threads | 2.1 s | 3.4 s |

Images that do not fit into memory as a whole: [a plan](../../specs/GIGAPIXEL.md).

## 6. Safety

- Decoders receive files from outside. Dimensions are checked against `max_pixels` before decoding, and decoders get their own allocation limits where they support them.
- A panic in a codec fails only its own job and releases its permits. This needs `panic = "unwind"`; the crate does not compile with `panic = "abort"`.
- An output side above the limit of the format (WebP 16383, JPEG and PNG 65535) is rejected with `TooLarge` before decoding, without stopping the other outputs. This can happen with a very long panorama.
- A running codec cannot be stopped from outside. A file that is slow to decode holds its thread until it finishes.

## 7. Errors

| Error | Meaning | HTTP |
|---|---|---|
| `InvalidConfig` | Invalid transformation or limits | none, startup fails |
| `UnsupportedFormat` | Not one of the supported formats | 415 |
| `TooLarge` | Too many pixels, too much memory or a side above the limit | 413 |
| `InvalidImage` | Damaged file, or the codec panicked | 422 |
| `Busy` | Queue is full or waiting took too long | 503 |
| `Input` | The caller's input stream failed | depends on the cause |
| `Encode` | Encoding failed | 500 |

## 8. Tests

- **Sizes:** every row of the tables above, rounding, 1-pixel sides, sources smaller than the box in one or both directions, no size at all.
- **Crop position:** a source with differently coloured corners, for every `position`.
- **EXIF:** all 8 orientations give the same picture, also together with `cover` and `position`.
- **Colour:** a Display P3 source gives the expected sRGB values. CMYK and grayscale JPEG, 16-bit PNG, palette PNG.
- **Transparency:** kept in PNG and WebP, replaced in JPEG. No dark edges after resizing `transparent.png`.
- **Damaged files:** truncated and random data for every format return errors, never a panic or a hang.
- **Metadata:** no EXIF, GPS or ICC in any output.
- **Tiles:** sizes and numbers for odd sides, exactly one tile, one pixel and long panoramas. Tiles of the largest level put together are the image. A fixed file can always be read; damaged ones are errors: cut off, offsets that do not grow or go beyond the end.
- **TIFF:** files of libtiff for every row of the table in section 9, and files put together in the test: the description at the start and at the end, the first image of several, raw photos, wrong counts and offsets. `probe_parts` gives the same as `probe`.
- **Memory:** see section 10.
- **Limits:** with parallel jobs the limits hold; a job borrows only free threads, and not more than `max_job_threads`; permits are released after success, error, panic and cancellation; `Busy` for a full queue and for the timeout.
- **Too large outputs:** a small and a heavy one with a low `max_job_memory`: the small one is made, the heavy one gets `TooLarge`. Outputs that fit alone but not together: the heaviest is left out, whatever their order. Nothing fits: the job fails without decoding.
- **`fits`** agrees with `process` for one output, for every format, with and without transparency, just below and just above the limit.
- **Fingerprint:** fixed expected values. Any changed setting changes it.
- **Threads:** the same bytes with 1, 2 and 8 threads, for HEIC, for tiles, and for WebP with and without transparency.
- **Real photos:** everything in `testdata/` (section 10) goes through every output format.

## 9. Structure

```
src/
  lib.rs
  config/            Limits, TransformConfig and their validation
  error/
  image/             Image, Shape: 8-bit RGB or RGBA pixels, used by everything below
  math/              rounding and sample ranges
  processor/
    mod.rs           ImageProcessor: queue, memory gate, result streams
    worker.rs        threads, priority, panics
    threads.rs       more threads for one image
    pipeline.rs      Output -> list of transforms, plan, fingerprint
  formats/
    mod.rs           Decoder and Encoder traits, list of formats, detect
    common.rs        shared by the formats of the `image` crate
    jpeg.rs  png.rs  gif.rs  webp.rs  heic.rs  tiff.rs
  tiles/
    mod.rs           levels
    index.rs         the start of the file, reading and writing
    encode.rs        cutting, halving, encoding
  transform/
    mod.rs           Transform trait
    orient.rs  srgb.rs  resize.rs  pad.rs  flatten.rs
    watermark.rs     later
benches/
  speed.rs           time
  constants.rs       memory constants, size and quality of the output
tests/
  memory.rs          real peak against the estimate
  memory_tiles.rs    the same for tiles
  memory_tiff.rs     the same for decoding TIFF
  tiff.rs            what a TIFF can contain
  suite.rs           everything through the public API
testdata/            real photos
```

`processor` knows only the traits. `formats` and `transform` do not know about each other. The traits are internal and not part of the API.

### Formats

A format implements one trait or both: GIF, HEIC and TIFF have only a decoder.

```rust
trait Decoder: Sync {
    fn format(&self) -> SourceFormat;
    fn matches(&self, head: &[u8]) -> bool;
    /// Does not decode pixels.
    fn header(&self, data: &[u8]) -> Result<Header>;
    fn parallel(&self, data: &[u8]) -> Result<Parallel>;
    fn decode(&self, data: &[u8], threads: usize) -> Result<Decoded>;
}

struct Parallel {
    threads: usize,               // more would have nothing to do. 1: cannot be divided
    memory: u64,                  // what every other thread adds
}

struct Header {
    shape: Shape,                 // size and transparency
    orientation: Orientation,
    memory: u64,                  // peak of `decode`, including the result
}

struct Decoded {
    image: Image,
    orientation: Orientation,     // what is still to be applied
    profile: Option<Vec<u8>>,     // ICC
}

trait Encoder: Sync {
    fn format(&self) -> OutputFormat;
    fn max_side(&self) -> u32;
    fn supports_alpha(&self) -> bool;
    /// Working memory of `encode`, without the image itself.
    fn memory(&self, shape: Shape, quality: Option<u8>) -> u64;
    /// Size of the result.
    fn result(&self, shape: Shape, quality: Option<u8>) -> u64;
    fn parallel(&self, shape: Shape) -> Parallel;
    fn encode(&self, image: &Image, quality: Option<u8>, threads: usize) -> Result<Vec<u8>>;
}
```

- Decoders return 8-bit RGB or RGBA. Grayscale, CMYK, palettes and 16 bits are converted inside the decoder.
- `zune-heic` already applies the rotation stored in HEIC, so its orientation is always normal. EXIF orientation of HEIC is ignored, otherwise the image would be rotated twice.
- A color profile above 16 MiB is ignored, as a damaged one: its size comes from the file, so a tiny picture could need any amount of memory. For TIFF, the size of the profile is also a part of the estimate.
- The codec crates are used only inside their own file. Replacing one does not touch anything else.

### TIFF

| Supported | `UnsupportedFormat` |
|---|---|
| Gray, RGB, RGBA, CMYK, with 8 or 16 bits | Palette, Lab, 1 bit per pixel, 32 bits, floating point |
| Not compressed, LZW, Deflate, PackBits, JPEG | ZSTD, which needs a C library, fax, and the old kind of JPEG |
| BigTIFF. Strips and tiles, samples together or in planes | More samples than the picture needs, in files with LZW or a predictor |

- Only the first image of the file, as with animations.
- **Raw photos of cameras look like TIFF** (DNG, NEF, CR2), and their first image is often a small preview. So a file whose first image says that it is a preview (`NewSubfileType`), one with `DNGVersion`, and one with `CR` at byte 8 are refused.
- **The description of the image is read here and not by the crate `tiff`.** `probe_parts` has only parts of the file, and what a file declares must be checked before something is allocated for it.
- **Strips with JPEG are decoded with `zune-jpeg`.** The crate `tiff` does not convert YCbCr to RGB.
- Strips are decoded right into the image, if they have the same samples. A file can be one single strip, and a separate buffer would double the memory.
- The limits of the crate are set from the estimate. Its defaults refuse a 47-megapixel file that is not compressed and has one strip, exactly what scanners write.
- CMYK is converted without its profile, as in JPEG.

### Transforms

Every change of pixels is a `Transform`, from EXIF rotation to the future watermark.

```rust
trait Transform: Send + Sync {
    /// Size and transparency of the result. Default: unchanged.
    fn output(&self, input: Shape) -> Shape { input }

    /// Returns the image as is if there is nothing to do.
    fn apply<'a>(&self, image: Cow<'a, Image>) -> Result<Cow<'a, Image>>;

    /// Adds the settings that affect the result.
    fn fingerprint(&self, out: &mut Fingerprint);
}
```

| Transform | Added when | Runs |
|---|---|---|
| `Orient` | always | once per source |
| `ToSrgb` | always | once per source |
| `Resize` | `width` or `height` is set | per output |
| `Watermark` | configured, later | per output |
| `Pad` | `fit: pad` | per output |
| `Flatten` | the encoder has no transparency | per output |

- **`Cow` avoids copies.** The decoded source is shared by all outputs and never changed. A transform that creates a new image returns it; one that edits pixels copies the source only if nobody has done so before. A full-size output without a watermark uses the source directly.
- A pipeline is built from `Output` alone. It does not depend on the source, so `plan` and `fingerprint` need no pixels: `plan` chains `output`, `fingerprint` chains `fingerprint`.
- Each transform starts its fingerprint with its own fixed tag. A transform that is not in the pipeline adds nothing, so new transforms do not change existing fingerprints.
- `Orient` and `ToSrgb` depend on the file, not on settings, and add nothing.
- The worker checks for cancellation between transforms.

**Adding a watermark** takes one file in `transform/`, a field in `TransformConfig` and a line in `pipeline.rs`. **Adding a format** takes one file in `formats/` and a line in the list.

## 10. Benchmarks

Two benchmarks and one test share the same images.

| What | Run by | Answers | Can fail |
|---|---|---|---|
| `speed` | hand | How long does each step take? | no |
| `constants` | hand, when a codec changes | What should D and E be? | no |
| `tests/memory.rs` | CI, and by hand with `internals` | Are D and E still correct? | **yes** |

Speed is not checked in CI: shared machines give unstable numbers.

### Images

Real photos are in the repository, in `testdata/`. Results on synthetic or enlarged images can mislead.

| File | Why |
|---|---|
| `detailed.jpg`, 12 MP | Leaves, grass or a city: many small details. Sets the constants |
| `smooth.jpg`, 12 MP | Sky, portrait or night: few details |
| `iphone.heic`, 24 MP | iPhone original: tiles, Display P3, taken in portrait. Needs the most memory |
| `rotated.jpg`, small | EXIF orientation 6. Made-up GPS, and marks `MOXYD-TEST-…` in EXIF, XMP and the comment, for the metadata tests |
| `screenshot.png` | Text, flat areas and a soft transparent shadow |
| `transparent.png`, small | Drawn for this project: a bright shape with soft edges. Fully transparent pixels are black, so a wrong resize shows dark edges |

- About 15 MB in total. Git keeps every version forever, so files are added once and not replaced.
- Only own photos, without recognisable people, documents or private places. They are under Apache-2.0 like the rest of the project, stated in `testdata/README.md`.
- `testdata/` is excluded from the published crate.
- Smaller sizes are made by scaling down the large photos. Nothing is scaled up.
- `noise`, the worst case, is generated and is the same on every run.
- More photos, for example 48 MP or private ones, can be placed in the folder `MOXYD_BENCH_IMAGES`. They are never committed.

### `speed`

Uses `divan`. Reports time and megapixels per second for:

- decoding, for every input format;
- every transform: `Orient` by 90 degrees, `ToSrgb`, `Resize` 12 MP → 1600 and → 512, `Pad`, `Flatten`;
- encoding, for every output format and size;
- decoding HEIC and encoding WebP on 1, 2, 4 and 8 threads;
- whole jobs through `ImageProcessor`: one preview, a set of four variants, full-size `optimized`;
- the same jobs in parallel, with `max_jobs` of 1, 2 and all cores.

### `constants`

Uses a counting allocator, one operation at a time, and prints one row per codec, image and size:

```
codec         image     size       constant  measured  bytes/px out  PSNR
webp encode   detailed  3000x4000  11.0      …         …             …
webp encode   noise     3000x4000  11.0      …         …             …
jpeg decode   detailed  3000x4000  4.0       …
```

- Encoders run at quality 75, 85, 90 and 100.
- A new constant is the highest value measured on real photos at 12 MP and above, plus 10%.
- `noise` does not set the constant. It gives the worst-case factor quoted in section 4.
- Output size and PSNR show whether another encoder is really better, not only faster.

The allocator sees only Rust memory. If a C library is ever used, its memory has to be measured differently.

### Memory test

`tests/memory.rs` is a separate binary with one test, so that nothing else allocates at the same time. For every codec and for whole jobs, on the photos from `testdata/` at 1600×1200 and 12 MP:

- the real peak must not exceed the estimate;
- the estimate must not exceed 1.5 times the real peak, otherwise the limit wastes memory;
- on two threads the peak must not exceed the estimate with the memory of the second one.

For `noise` the peak must stay within 4 times the estimate.

`memory_tiles.rs` and `memory_tiff.rs` do the same for tiles, and for TIFF with one strip, many strips and 16 bits.

### Access to internals

`Decoder`, `Encoder` and `Transform` are private, but benchmarks and `tests/` see only the public API. A feature `internals`, off by default, exposes them in a `#[doc(hidden)]` module, together with a writer of TIFF files for tests, which `moxyd_core` uses too. The benchmarks, the memory tests and `tests/tiff.rs` require this feature:

```
cargo test  -p moxyd_image --features internals
cargo bench -p moxyd_image --features internals
```

Results worth keeping go to `BENCHMARKS.md`, with the date, machine and crate versions.

## 11. Later

- Every image in its own process, with a hard memory limit: [`PROCESSES_SPEC.md`](PROCESSES_SPEC.md).
- **Watermarks**, step 7: image, position, opacity and size relative to the output. The caller passes the image as bytes, because this crate does not know about storage. Its content is part of the fingerprint.
- AVIF output, animated images.
- TIFF with 1 bit per pixel, as from scanners in black and white. Try real files before promising anything.
