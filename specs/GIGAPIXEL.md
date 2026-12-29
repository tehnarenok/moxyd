# Images that do not fit into memory

Planned, but only if somebody has such images. When it is built, this moves into the specs of the crates, and the file goes away.

**Goal:** make tiles and small variants of an image without ever holding all of it.

## 1. When it is needed

[Tiles](../packages/moxyd_image/SPEC.md#5-tiles) need about 4.3 bytes of memory per pixel, so more memory is the first answer:

| Image | As a whole | In bands |
|---|---|---|
| Scan, 5735×8268, 47 megapixels | 0.2 GB | not needed |
| A3 at 1200 dpi, 14031×19843, 278 megapixels | 1.2 GB | 0.3 GB |
| 40000×25000, 1 gigapixel | 4.3 GB | 0.8 GB |

There is no setting. An image that fits into `max_job_memory` is processed as before. Only if it does not, and its format allows it, it is processed in bands. `max_pixels` still applies.

## 2. Which formats

| Format | |
|---|---|
| TIFF with strips or tiles | Yes. Every strip can be read and decoded on its own |
| TIFF, one strip, not compressed | Yes. The place of every row can be calculated |
| TIFF, one compressed strip | No |
| PNG | Yes, row by row, from the beginning to the end |
| PNG, interlaced | No |
| JPEG, HEIC, WebP, GIF | No, the decoders we use return only the whole image |

Images that are turned by 90 degrees (orientation 5 to 8) are not supported either: the first row of the result needs all rows of the source.

What is not supported stays as it is today: the original is stored, and this image has no such variant.

## 3. How it works

A **band** is as many rows as a tile is high.

```
storage ──> decoder ──> level max ──> level max-1 ──> … ──> level 0
 parts      one band    encode tiles   encode tiles
 of _orig               then halve     then halve
```

1. Decode the next band of the source.
2. Cut it into tiles and encode them, on all threads that the job can borrow.
3. Halve the band and add it to the band of the next smaller level. When that one is full, do the same with it.
4. At the end of the image, finish the bands that are not full.

- The file is the same as for other images, byte by byte.
- Halving needs pairs of rows, so a level keeps one row until its pair has come.
- **Encoded tiles stay in memory until the end,** because the small levels are first in the file. They are about 0.5 bytes per pixel in the estimate, most of the memory in the table above.
- **Small variants of the same image:** halve in bands in the same way until the image is less than four times as wide as the result, then continue as usual. The same goes for tiles with `width` or `height`. The result differs a little from one that is resized in one step.

**Memory estimate**

```
bands  = 2 × width × tile × C          all levels together
source = what is read ahead, at most 2 bands
output = threads × tile² × (C + E)
result = pixels × 4/3 × R
```

## 4. Reading the source

Today the whole original is read into `source_memory` before a job starts. Here the job says what it needs:

```rust
/// For `ImageProcessor`. Implemented by `moxyd_core` on top of `Storage::read_part`.
pub trait Source: Send {
    fn size(&self) -> u64;
    fn read(&mut self, range: Range<u64>) -> BoxFuture<'_, Result<Bytes>>;
}
```

- Decoders are not async. A task reads ahead, and the image thread takes the parts from a channel.
- All parts are pinned to one version of the file, as for tiles, see `read_part` in the [spec of `moxyd_storage`](../packages/moxyd_storage/SPEC.md#read).
- **Only one such image at a time.** Its thread also waits for the network, and several of them could take all threads away from small images.
- No limit for the whole time, only for a pause: 60 seconds without any progress end the job.
- `variant_wait` is far too short for the first request. Use `mode: default_sync`.

## 5. What changes where

| Crate | Change |
|---|---|
| `moxyd_image` | Decoders that return bands, levels in bands, `Source`, estimate |
| `moxyd_core` | `Source` on top of the storage, one such image at a time |

Config, URLs, the file with tiles and all other crates stay the same.

## 6. Tests

- **The same tiles** as when the image is processed as a whole, byte by byte, for all formats of section 2, odd sizes, and heights that are not a multiple of a tile.
- **Memory:** the peak stays below the estimate, and does not depend on the height except for the results.
- **Source:** a file that is replaced, a storage that is slow, one that stops answering. The client goes away.
- **Others are not blocked:** small images are made while a large one is running.
