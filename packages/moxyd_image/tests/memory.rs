//! Compares the memory estimates with the real peak. One test, so that nothing
//! else allocates at the same time:
//!
//! ```sh
//! cargo test -p moxyd_image --features internals --test memory
//! ```

#[path = "../benches/support/mod.rs"]
mod support;

use bytes::Bytes;
use futures::{StreamExt, stream};
use moxyd_image::{
    BoxError, Error, Fit, ImageProcessor, Job, Limits, Output, OutputFormat, TransformConfig,
    internals::{
        Decoder, FIXED_MEMORY, Image, Pipeline, Shape, decoder, encoder, estimate, estimate_decoded,
    },
    probe,
};
use support::{
    Counting, ENCODINGS, check, file, measure, noise, on_threads, picture, scaled, transparent,
    width,
};

#[global_allocator]
static ALLOCATOR: Counting = Counting;

/// How much worse than a photo noise may be.
const NOISE: u64 = 4;

#[test]
fn estimates_match_the_real_peak() {
    let mut failures = Vec::new();
    decoders(&mut failures);
    encoders(&mut failures);
    jobs(&mut failures);
    unused_alpha(&mut failures);
    assert!(failures.is_empty(), "\n{}", failures.join("\n"));
}

fn decoders(failures: &mut Vec<String>) {
    let photo = picture(&file("detailed.jpg"));
    let shadow = transparent(&photo);
    let encoded = |image: &Image, format| encoder(format).encode(image, Some(80), 1).unwrap();

    for (name, data) in [
        ("detailed.jpg", file("detailed.jpg")),
        ("smooth.jpg", file("smooth.jpg")),
        ("iphone.heic", file("iphone.heic")),
        ("screenshot.png", file("screenshot.png")),
        ("detailed as PNG", encoded(&photo, OutputFormat::Png)),
        ("detailed as WebP", encoded(&photo, OutputFormat::Webp)),
        ("transparent as WebP", encoded(&shadow, OutputFormat::Webp)),
    ] {
        let decoder: &dyn Decoder = decoder(&data).unwrap();
        let (header, header_peak) = measure(|| decoder.header(&data).unwrap());
        assert!(header_peak <= data.len() as u64 + FIXED_MEMORY, "{name}");
        let parallel = decoder.parallel(&data).unwrap();
        on_threads(parallel, |threads, more| {
            let (_, peak) = measure(|| decoder.decode(&data, threads).unwrap());
            let name = format!("decode {name} on {threads} threads");
            let estimate = header.memory + more + FIXED_MEMORY;
            check(failures, &name, estimate, peak, threads == 1);
        });
    }
}

fn encoders(failures: &mut Vec<String>) {
    let photos = ["detailed.jpg", "smooth.jpg", "iphone.heic"].map(|name| picture(&file(name)));

    for (width, height) in [(1600, 1200), (4000, 3000)] {
        for (format, quality) in ENCODINGS {
            let encoder = encoder(format);
            let shape = Shape::new(width, height, false);
            on_threads(encoder.parallel(shape), |threads, more| {
                let name =
                    format!("encode {format:?} {quality:?} {width}x{height} on {threads} threads");
                let estimate = encoder.memory(shape, quality) + more + FIXED_MEMORY;

                // The memory depends on the details, and one constant has to cover
                // all photos. So only the largest peak must be close to it.
                let peak = photos
                    .iter()
                    .map(|photo| scaled(photo, width, height))
                    .map(|photo| measure(|| encoder.encode(&photo, quality, threads).unwrap()).1)
                    .max()
                    .unwrap();
                check(failures, &name, estimate, peak, threads == 1);
            });
        }

        let image = transparent(&scaled(&photos[0], width, height));
        for format in [OutputFormat::Png, OutputFormat::Webp] {
            let encoder = encoder(format);
            on_threads(encoder.parallel(image.shape()), |threads, more| {
                let estimate = encoder.memory(image.shape(), None) + more + FIXED_MEMORY;
                let (_, peak) = measure(|| encoder.encode(&image, None, threads).unwrap());
                let name =
                    format!("encode transparent {format:?} {width}x{height} on {threads} threads");
                check(failures, &name, estimate, peak, threads == 1);
            });
        }

        for alpha in [false, true] {
            let image = noise(Shape::new(width, height, alpha));
            for format in OutputFormat::ALL {
                let encoder = encoder(format);
                if alpha && !encoder.supports_alpha() {
                    continue;
                }
                let estimate = encoder.memory(image.shape(), None) + FIXED_MEMORY;
                let (_, peak) = measure(|| encoder.encode(&image, None, 1).unwrap());
                let name = format!("encode noise {format:?} {width}x{height}, alpha: {alpha}");
                check(failures, &name, estimate * NOISE, peak, false);
            }
        }
    }
}

fn jobs(failures: &mut Vec<String>) {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .build()
        .unwrap();
    let processor = ImageProcessor::new(Limits {
        max_jobs: 1,
        max_memory: 4 << 30,
        ..Limits::default()
    })
    .unwrap();

    let output = |transform: TransformConfig, format| Output {
        transform,
        format,
        quality: None,
        tiles: None,
    };
    let preview = || vec![output(width(512), OutputFormat::Webp)];
    let pad = TransformConfig {
        height: Some(3000),
        fit: Some(Fit::Pad),
        ..width(3000)
    };

    for (file_name, name, outputs, tight) in [
        ("detailed.jpg", "preview", preview(), true),
        ("smooth.jpg", "preview", preview(), true),
        ("iphone.heic", "preview", preview(), true),
        ("rotated.jpg", "preview", preview(), true),
        ("screenshot.png", "preview", preview(), false),
        (
            "screenshot.png",
            "large JPEG",
            vec![output(width(2400), OutputFormat::Jpeg)],
            false,
        ),
        (
            "iphone.heic",
            "large JPEG",
            vec![output(width(4000), OutputFormat::Jpeg)],
            true,
        ),
        (
            "iphone.heic",
            "original size",
            vec![output(TransformConfig::default(), OutputFormat::Webp)],
            true,
        ),
        (
            "detailed.jpg",
            "margins",
            vec![output(pad, OutputFormat::Jpeg)],
            true,
        ),
        (
            "detailed.jpg",
            "set of variants",
            vec![
                output(width(1600), OutputFormat::Webp),
                output(width(1600), OutputFormat::Jpeg),
                output(width(512), OutputFormat::Webp),
                output(width(512), OutputFormat::Jpeg),
            ],
            true,
        ),
        // All results are kept until the end.
        (
            "detailed.jpg",
            "ten large variants",
            (81..=90)
                .map(|quality| Output {
                    transform: width(3000),
                    format: OutputFormat::Jpeg,
                    quality: Some(quality),
                    tiles: None,
                })
                .collect(),
            // The constant for results covers the most detailed photo.
            false,
        ),
    ] {
        let data = Bytes::from(file(file_name));
        let source = probe(&data).unwrap();
        let pipelines: Vec<_> = outputs
            .iter()
            .map(|output| Pipeline::new(output).unwrap())
            .collect();
        let estimate = estimate(&source, &pipelines);

        let (results, peak) = measure(|| {
            runtime.block_on(async {
                let input = stream::iter([Ok::<_, BoxError>(data)]);
                let job = Job {
                    outputs,
                    max_pixels: u64::MAX,
                };
                let processed = processor.process(input, job).await?;
                processed
                    .images
                    .collect::<Vec<_>>()
                    .await
                    .into_iter()
                    .collect()
            })
        });
        let _: Vec<_> = Result::<_, Error>::unwrap(results);
        check(
            failures,
            &format!("job {file_name}, {name}"),
            estimate,
            peak,
            tight,
        );
    }
}

/// A job returns memory after decoding if its alpha channel is not used. What it
/// keeps must be enough for the rest.
fn unused_alpha(failures: &mut Vec<String>) {
    // The photo that needs the most.
    let photo = scaled(&picture(&file("iphone.heic")), 1600, 1200);
    let shape = Shape::new(photo.shape().width, photo.shape().height, true);
    let pixels = photo.data().as_chunks::<3>().0;
    let rgba = pixels
        .iter()
        .flat_map(|&[r, g, b]| [r, g, b, 255])
        .collect();
    let mut rgba = Image::new(shape, rgba).unwrap();
    rgba.drop_unused_alpha();

    for format in OutputFormat::ALL {
        let pipeline = Pipeline::new(&Output {
            transform: TransformConfig::default(),
            format,
            quality: None,
            tiles: None,
        })
        .unwrap();
        let (_, peak) = measure(|| {
            let image = pipeline.transform(&rgba, || false).unwrap().unwrap();
            pipeline.encode(&image, 1).unwrap()
        });
        let estimate = estimate_decoded(rgba.memory(), rgba.shape(), &[pipeline]);
        let name = format!("unused alpha, {format:?}");
        check(failures, &name, estimate, rgba.memory() + peak, true);
    }
}
