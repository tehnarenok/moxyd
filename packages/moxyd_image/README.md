# moxyd_image

Turns one image into one or more others: resized, cropped, in another format, without metadata such as the place where a photo was taken.

- **In:** JPEG, PNG, GIF, WebP, HEIC, TIFF. **Out:** JPEG, PNG, WebP.
- **Tiles:** a large image in several sizes, cut into squares, in one file.
- Pure Rust, no C libraries.
- **Limits for memory and CPU.** Images wait for their turn on threads of their own, so the server stays fast.

```rust,no_run
use bytes::Bytes;
use futures::{StreamExt, TryStreamExt, stream};
use moxyd_image::{ImageProcessor, Job, Limits, Output, OutputFormat, TransformConfig};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    // Once per process: it owns the queue and the threads.
    let processor = ImageProcessor::new(Limits::default())?;

    let photo = std::fs::read("photo.heic")?;
    let small = Output {
        transform: TransformConfig { width: Some(320), ..Default::default() },
        format: OutputFormat::Webp,
        quality: None,
        tiles: None,
    };
    let job = Job { outputs: vec![small], max_pixels: 50_000_000 };
    let input = stream::iter([Ok(photo.into())]);

    // One result after the other, as soon as each is ready.
    let mut result = processor.process(input, job).await?;
    while let Some(image) = result.images.next().await {
        let image = image?;
        let data: Vec<Bytes> = image.body.try_collect().await?;
        std::fs::write("small.webp", data.concat())?;
    }
    Ok(())
}
```

## Tests and benchmarks

```sh
cargo test  -p moxyd_image --features internals
cargo bench -p moxyd_image --features internals
```

More: [specification](SPEC.md), and [a plan](PROCESSES_SPEC.md) to process images in separate processes after v1.
