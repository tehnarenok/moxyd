//! Time of every step and of whole jobs:
//!
//! ```sh
//! cargo bench -p moxyd_image --features internals --bench speed
//! ```
//!
//! Megapixels per second are shown as items: `Mitem/s`.

mod support;

use std::{borrow::Cow, sync::LazyLock, thread};

use bytes::Bytes;
use divan::{Bencher, counter::ItemsCount};
use futures::{StreamExt, future::join_all, stream};
use moxyd_image::{
    Background, BoxError, Fit, ImageProcessor, Job, Limits, Output, OutputFormat, Position,
    TransformConfig,
    internals::{
        Flatten, Image, Orient, Orientation, Pad, Resize, Target, ToSrgb, Transform, decoder,
        encoder,
    },
};
use support::{file, picture, scaled, transparent, width};

/// 3000x4000.
static PHOTO: LazyLock<Image> = LazyLock::new(|| picture(&file("detailed.jpg")));

fn main() {
    divan::main();
}

fn decoded(name: &str) -> Vec<u8> {
    // Formats without a photo of their own are made from one.
    match name {
        "detailed.webp" => encoder(OutputFormat::Webp)
            .encode(&PHOTO, Some(80), 1)
            .unwrap(),
        "detailed.png" => encoder(OutputFormat::Png).encode(&PHOTO, None, 1).unwrap(),
        "detailed.gif" => {
            use image::{ExtendedColorType, codecs::gif::GifEncoder};
            let photo = scaled(&PHOTO, 1600, 1200);
            let (width, height) = photo.shape().size();
            let mut data = Vec::new();
            GifEncoder::new(&mut data)
                .encode(photo.data(), width, height, ExtendedColorType::Rgb8)
                .unwrap();
            data
        }
        name => file(name),
    }
}

#[divan::bench(sample_count = 10, args = [
    "detailed.jpg", "smooth.jpg", "iphone.heic", "screenshot.png",
    "detailed.png", "detailed.webp", "detailed.gif",
])]
fn decode(bencher: Bencher, name: &str) {
    let data = decoded(name);
    let decoder = decoder(&data).unwrap();
    let pixels = decoder.header(&data).unwrap().shape.pixels();
    bencher
        .counter(ItemsCount::new(pixels))
        .bench_local(|| decoder.decode(&data, 1).unwrap().image);
}

const THREADS: [usize; 4] = [1, 2, 4, 8];

#[divan::bench(sample_count = 5, args = THREADS)]
fn decode_heic_on_threads(bencher: Bencher, threads: usize) {
    let data = file("iphone.heic");
    let decoder = decoder(&data).unwrap();
    bencher.bench_local(|| decoder.decode(&data, threads).unwrap().image);
}

#[divan::bench(sample_count = 5, consts = [512, 1600, 4000], args = THREADS)]
fn encode_webp_on_threads<const SIDE: u32>(bencher: Bencher, threads: usize) {
    let image = scaled(&PHOTO, SIDE, SIDE);
    let encoder = encoder(OutputFormat::Webp);
    bencher.bench_local(|| encoder.encode(&image, None, threads).unwrap());
}

fn transform(bencher: Bencher, image: &Image, transform: &dyn Transform) {
    bencher
        .counter(ItemsCount::new(image.shape().pixels()))
        .bench_local(|| transform.apply(Cow::Borrowed(image)).unwrap().into_owned());
}

#[divan::bench(sample_count = 20)]
fn orient_90(bencher: Bencher) {
    transform(bencher, &PHOTO, &Orient(Orientation::from_exif(6)));
}

#[divan::bench(sample_count = 20)]
fn to_srgb(bencher: Bencher) {
    let profile = moxcms::ColorProfile::new_display_p3().encode().unwrap();
    transform(bencher, &PHOTO, &ToSrgb(Some(profile)));
}

#[divan::bench(sample_count = 20, args = [1600, 512])]
fn resize(bencher: Bencher, side: u32) {
    transform(bencher, &PHOTO, &fit(side));
}

#[divan::bench(sample_count = 20, args = [1600, 512])]
fn resize_transparent(bencher: Bencher, side: u32) {
    transform(bencher, &transparent(&PHOTO), &fit(side));
}

fn fit(side: u32) -> Resize {
    Resize {
        target: Target::Box {
            width: side,
            height: side,
        },
        fit: Fit::Inside,
        position: Position::Center,
        enlarge: false,
    }
}

#[divan::bench(sample_count = 20)]
fn pad(bencher: Bencher) {
    let pad = Pad {
        width: 4000,
        height: 4000,
        position: Position::Center,
        background: Background::default(),
    };
    transform(bencher, &PHOTO, &pad);
}

#[divan::bench(sample_count = 20)]
fn flatten(bencher: Bencher) {
    transform(bencher, &transparent(&PHOTO), &Flatten([255; 3]));
}

#[divan::bench(
    sample_count = 5,
    consts = [512, 1600, 4000],
    args = OutputFormat::ALL,
)]
fn encode<const SIDE: u32>(bencher: Bencher, format: OutputFormat) {
    let image = scaled(&PHOTO, SIDE, SIDE);
    bencher
        .counter(ItemsCount::new(image.shape().pixels()))
        .bench_local(|| {
            encoder(format)
                .encode(&image, format.default_quality(), 1)
                .unwrap()
        });
}

fn webp(transform: TransformConfig) -> Output {
    Output {
        transform,
        format: OutputFormat::Webp,
        quality: None,
        tiles: None,
    }
}

fn outputs(name: &str) -> Vec<Output> {
    match name {
        "preview" => vec![webp(width(512))],
        "four variants" => [128, 512, 1024, 1600].map(|side| webp(width(side))).into(),
        _ => vec![webp(TransformConfig::default())],
    }
}

/// `count` jobs at once, on `threads` threads.
fn jobs(bencher: Bencher, name: &str, count: usize, threads: usize) {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let processor = ImageProcessor::new(Limits {
        max_jobs: threads,
        max_job_threads: None,
        max_memory: 4 << 30,
        max_job_memory: None,
        max_queue: count,
        queue_timeout: std::time::Duration::from_secs(600),
    })
    .unwrap();
    let data = Bytes::from(file("detailed.jpg"));

    bencher
        .counter(ItemsCount::new(PHOTO.shape().pixels() * count as u64))
        .bench_local(|| {
            runtime.block_on(join_all((0..count).map(|_| async {
                let input = stream::iter([Ok::<_, BoxError>(data.clone())]);
                let job = Job {
                    outputs: outputs(name),
                    max_pixels: u64::MAX,
                };
                let processed = processor.process(input, job).await.unwrap();
                processed
                    .images
                    .for_each(async |image| drop(image.unwrap()))
                    .await;
            })))
        });
}

#[divan::bench(sample_count = 5, args = ["preview", "four variants", "optimized"])]
fn job(bencher: Bencher, name: &str) {
    jobs(bencher, name, 1, 1);
}

fn all_cores() -> usize {
    thread::available_parallelism().map_or(1, |cores| cores.get())
}

#[divan::bench(sample_count = 3, args = ["preview", "four variants", "optimized"])]
fn parallel_1(bencher: Bencher, name: &str) {
    jobs(bencher, name, 8, 1);
}

#[divan::bench(sample_count = 3, args = ["preview", "four variants", "optimized"])]
fn parallel_2(bencher: Bencher, name: &str) {
    jobs(bencher, name, 8, 2);
}

#[divan::bench(sample_count = 3, args = ["preview", "four variants", "optimized"])]
fn parallel_all_cores(bencher: Bencher, name: &str) {
    jobs(bencher, name, 8, all_cores());
}
