//! Everything through the public API, with real codecs.
//!
//! `fixtures` holds small files that cannot be made here: CMYK, palettes,
//! a progressive JPEG and HEIC. They show four colors, see `QUARTERS`.

use std::{fs, io, path::Path};

use bytes::Bytes;
use futures::{Stream, StreamExt, TryStreamExt, stream};
use image::{
    DynamicImage, ExtendedColorType, GenericImageView, ImageEncoder, Rgb, RgbImage, Rgba,
    RgbaImage,
    codecs::{gif::GifEncoder, jpeg::JpegEncoder, png::PngEncoder, webp::WebPEncoder},
};
use moxcms::ColorProfile;
use moxyd_image::{
    Aspect, Background, BoxError, Error, Fit, ImageInfo, ImageProcessor, Job, Limits, Output,
    OutputFormat, Position, SourceFormat, Tile, TileIndex, Tiles, TransformConfig, detect,
    fingerprint, plan, probe,
};

const RED: [u8; 3] = [200, 30, 40];
const GREEN: [u8; 3] = [40, 180, 60];
const BLUE: [u8; 3] = [30, 60, 190];
const WHITE: [u8; 3] = [240, 240, 240];

/// Top left, top right, bottom left, bottom right.
const QUARTERS: [[u8; 3]; 4] = [RED, GREEN, BLUE, WHITE];

const POSITIONS: [Position; 9] = [
    Position::TopLeft,
    Position::Top,
    Position::TopRight,
    Position::Left,
    Position::Center,
    Position::Right,
    Position::BottomLeft,
    Position::Bottom,
    Position::BottomRight,
];

// ---------------------------------------------------------------- helpers

fn read(folder: &str, name: &str) -> Vec<u8> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    fs::read(root.join(folder).join(name)).unwrap()
}

fn testdata(name: &str) -> Vec<u8> {
    read("testdata", name)
}

fn fixture(name: &str) -> Vec<u8> {
    read("tests/fixtures", name)
}

fn processor() -> ImageProcessor {
    ImageProcessor::new(Limits {
        max_jobs: 2,
        max_memory: 2 << 30,
        ..Limits::default()
    })
    .unwrap()
}

/// In uneven pieces, as from a network.
fn chunks(data: &[u8]) -> impl Stream<Item = Result<Bytes, BoxError>> + Send + use<> {
    let chunks: Vec<_> = data
        .chunks(60_001)
        .map(|chunk| Ok(Bytes::copy_from_slice(chunk)))
        .collect();
    stream::iter(chunks)
}

fn output(transform: TransformConfig, format: OutputFormat) -> Output {
    Output {
        transform,
        format,
        tiles: None,
        quality: match format {
            OutputFormat::Png => None,
            _ => Some(95),
        },
    }
}

fn png(transform: TransformConfig) -> Output {
    output(transform, OutputFormat::Png)
}

fn boxed(width: u32, height: u32, fit: Fit) -> TransformConfig {
    TransformConfig {
        width: Some(width),
        height: Some(height),
        fit: Some(fit),
        ..Default::default()
    }
}

/// Encoded results in the order of `outputs`.
async fn try_encode(data: &[u8], outputs: Vec<Output>) -> Result<Vec<Vec<u8>>, Error> {
    let info = probe(data);
    let count = outputs.len();
    let plans: Vec<_> = outputs
        .iter()
        .map(|output| info.as_ref().ok().and_then(|info| plan(info, output).ok()))
        .collect();
    let job = Job {
        outputs,
        max_pixels: 100_000_000,
    };

    let processed = processor().process(chunks(data), job).await?;
    assert_eq!(processed.source, info.unwrap());

    let mut results = vec![vec![]; count];
    let images: Vec<_> = processed.images.try_collect().await?;
    assert_eq!(images.len(), count);
    for image in images {
        let body: Vec<Bytes> = image.body.try_collect().await?;
        let body = body.concat();
        assert_eq!(body.len() as u64, image.size);
        let decoded = image::load_from_memory(&body).unwrap();
        assert_eq!(decoded.dimensions(), (image.width, image.height));
        assert_eq!(plans[image.index], Some(decoded.dimensions()));
        results[image.index] = body;
    }
    Ok(results)
}

async fn encode(data: &[u8], output: Output) -> Vec<u8> {
    try_encode(data, vec![output]).await.unwrap().remove(0)
}

async fn process(data: &[u8], output: Output) -> DynamicImage {
    image::load_from_memory(&encode(data, output).await).unwrap()
}

/// Flat quarters of different colors.
fn quarters(width: u32, height: u32) -> RgbImage {
    RgbImage::from_fn(width, height, |x, y| {
        let index = u32::from(x >= width / 2) + 2 * u32::from(y >= height / 2);
        Rgb(QUARTERS[index as usize])
    })
}

fn to_png(image: &RgbImage) -> Vec<u8> {
    let mut data = Vec::new();
    image
        .write_with_encoder(PngEncoder::new(&mut data))
        .unwrap();
    data
}

fn rgba_to_png(image: &RgbaImage) -> Vec<u8> {
    let mut data = Vec::new();
    image
        .write_with_encoder(PngEncoder::new(&mut data))
        .unwrap();
    data
}

/// An EXIF block with nothing but the orientation.
fn exif(orientation: u8) -> Vec<u8> {
    let mut data = b"II*\0\x08\0\0\0\x01\0".to_vec();
    data.extend([0x12, 0x01, 3, 0, 1, 0, 0, 0, orientation, 0, 0, 0]);
    data.extend([0; 4]);
    data
}

#[track_caller]
fn assert_close(actual: &[u8], expected: &[u8], tolerance: u8) {
    let close = actual
        .iter()
        .zip(expected)
        .all(|(a, b)| a.abs_diff(*b) <= tolerance);
    assert!(close, "{actual:?} is not close to {expected:?}");
}

/// The four quarters, sampled in their middle.
#[track_caller]
fn assert_quarters(image: &DynamicImage, tolerance: u8) {
    let (width, height) = image.dimensions();
    let image = image.to_rgb8();
    for (index, expected) in QUARTERS.iter().enumerate() {
        let (x, y) = (index as u32 % 2, index as u32 / 2);
        let pixel = image.get_pixel(width / 4 + x * width / 2, height / 4 + y * height / 2);
        assert_close(&pixel.0, expected, tolerance);
    }
}

// ------------------------------------------------------------------ sizes

#[tokio::test]
async fn sizes_follow_the_tables() {
    let square = Some(Aspect::new(1, 1).unwrap());
    let wide = Some(Aspect::new(16, 9).unwrap());
    let none = TransformConfig::default;
    let width = |width| TransformConfig {
        width: Some(width),
        ..none()
    };
    let height = |height| TransformConfig {
        height: Some(height),
        ..none()
    };
    let enlarged = |config| TransformConfig {
        enlarge: Some(true),
        ..config
    };

    for ((source_width, source_height), config, expected) in [
        // The examples of the specification.
        ((4000, 3000), boxed(800, 800, Fit::Cover), (800, 800)),
        ((4000, 3000), boxed(800, 800, Fit::Pad), (800, 800)),
        ((4000, 3000), boxed(800, 800, Fit::Inside), (800, 600)),
        ((4000, 3000), width(800), (800, 600)),
        ((4000, 3000), height(800), (1067, 800)),
        (
            (4000, 3000),
            TransformConfig {
                aspect: wide,
                ..width(800)
            },
            (800, 450),
        ),
        (
            (4000, 3000),
            TransformConfig {
                aspect: square,
                ..height(800)
            },
            (800, 800),
        ),
        ((300, 300), boxed(800, 450, Fit::Cover), (300, 169)),
        ((4000, 3000), none(), (4000, 3000)),
        // Smaller than the box in both directions, or in one.
        ((300, 200), boxed(800, 800, Fit::Pad), (800, 800)),
        ((300, 200), boxed(800, 800, Fit::Inside), (300, 200)),
        ((300, 200), width(800), (300, 200)),
        ((300, 200), height(800), (300, 200)),
        ((1000, 400), boxed(800, 800, Fit::Cover), (400, 400)),
        ((400, 1000), boxed(800, 800, Fit::Cover), (400, 400)),
        ((1000, 400), boxed(800, 800, Fit::Inside), (800, 320)),
        // The same, scaled up.
        (
            (300, 300),
            enlarged(boxed(800, 450, Fit::Cover)),
            (800, 450),
        ),
        (
            (300, 200),
            enlarged(boxed(800, 800, Fit::Inside)),
            (800, 533),
        ),
        ((300, 200), enlarged(width(800)), (800, 533)),
        ((300, 200), enlarged(height(800)), (1200, 800)),
        // At least one pixel.
        ((4000, 3), width(100), (100, 1)),
        ((1, 1), width(1), (1, 1)),
        ((1, 1), boxed(100, 1, Fit::Cover), (1, 1)),
        ((5, 5), boxed(100, 1, Fit::Cover), (5, 1)),
        ((1000, 1), boxed(1, 1000, Fit::Cover), (1, 1)),
        ((1000, 1), boxed(3, 5, Fit::Pad), (3, 5)),
    ] {
        let name = format!("{source_width}x{source_height} {config:?}");
        let info = ImageInfo {
            format: SourceFormat::Png,
            width: source_width,
            height: source_height,
            alpha: false,
            decode_memory: 0,
        };
        assert_eq!(
            plan(&info, &png(config.clone())).unwrap(),
            expected,
            "{name}"
        );

        // `process` compares the real size with the plan.
        let source = to_png(&RgbImage::from_pixel(source_width, source_height, Rgb(RED)));
        let result = process(&source, png(config.clone())).await.to_rgb8();
        assert_eq!(result.dimensions(), expected, "{name}");

        // A flat color stays flat up to the edges.
        if config.fit != Some(Fit::Pad) {
            assert!(result.pixels().all(|pixel| pixel.0 == RED), "{name}");
        }
    }
}

#[tokio::test]
async fn results_that_a_format_cannot_hold_are_too_large() {
    let panorama = to_png(&RgbImage::new(17_000, 2));
    let original = TransformConfig::default;

    let info = probe(&panorama).unwrap();
    let webp = output(original(), OutputFormat::Webp);
    assert!(matches!(plan(&info, &webp), Err(Error::TooLarge(_))));
    let result = try_encode(&panorama, vec![webp]).await;
    assert!(matches!(result, Err(Error::TooLarge(_))));

    encode(&panorama, output(original(), OutputFormat::Jpeg)).await;
}

/// Sorted by index: `true` for a result, `false` for `TooLarge`.
async fn made(max_job_memory: u64, data: &[u8], outputs: Vec<Output>) -> Vec<bool> {
    let processor = ImageProcessor::new(Limits {
        max_job_memory: Some(max_job_memory),
        ..Limits::default()
    });
    let job = Job {
        outputs: outputs.clone(),
        max_pixels: 100_000_000,
    };
    let processed = processor.unwrap().process(chunks(data), job).await;
    let images: Vec<_> = processed.unwrap().images.collect().await;
    assert_eq!(images.len(), outputs.len());

    let mut made = vec![false; outputs.len()];
    for image in images {
        match image {
            Ok(image) => made[image.index] = true,
            Err(err) => assert!(matches!(err, Error::TooLarge(_)), "{err}"),
        }
    }
    made
}

fn wide(width: u32, format: OutputFormat) -> Output {
    let config = TransformConfig {
        width: Some(width),
        ..Default::default()
    };
    Output {
        quality: None,
        ..output(config, format)
    }
}

#[tokio::test]
async fn an_output_that_is_too_large_does_not_stop_the_others() {
    use OutputFormat::{Jpeg, Webp};

    // The WebP of the full size needs 16 MiB, everything else less than 7.
    let source = to_png(&quarters(1000, 1000));
    let (small, full) = (wide(40, Jpeg), wide(1000, Webp));
    for (outputs, expected) in [
        (vec![small.clone(), full.clone()], [true, false]),
        (vec![full, small], [false, true]),
    ] {
        assert_eq!(made(8 << 20, &source, outputs).await, expected);
    }

    // The format cannot hold this side.
    let panorama = to_png(&RgbImage::new(17_000, 2));
    let outputs = [Webp, Jpeg].map(|format| output(TransformConfig::default(), format));
    assert_eq!(
        made(512 << 20, &panorama, outputs.into()).await,
        [false, true]
    );
}

#[tokio::test]
async fn the_heaviest_output_is_left_out_if_not_all_fit_together() {
    // 17.3 and 10 MiB alone, 18.3 MiB together.
    let source = to_png(&quarters(1000, 1000));
    let [large, small] = [1000, 600].map(|width| wide(width, OutputFormat::Png));
    for output in [&large, &small] {
        let alone = made(18 << 20, &source, vec![output.clone()]).await;
        assert_eq!(alone, [true]);
    }
    for (outputs, expected) in [
        (vec![large.clone(), small.clone()], [false, true]),
        (vec![small, large], [true, false]),
    ] {
        assert_eq!(made(18 << 20, &source, outputs).await, expected);
    }
}

/// Decoding 16 bits needs more than each of these outputs alone, but not more
/// than all of them together.
#[tokio::test]
async fn the_heaviest_output_is_found_if_decoding_needs_more() {
    let pixels = vec![0; 1000 * 1000 * 3 * 2];
    let mut source = Vec::new();
    PngEncoder::new(&mut source)
        .write_image(&pixels, 1000, 1000, ExtendedColorType::Rgb16)
        .unwrap();

    let [large, medium, small] = [600, 550, 450].map(|width| wide(width, OutputFormat::Png));
    for (outputs, expected) in [
        (
            vec![small.clone(), medium.clone(), large.clone()],
            [true, true, false],
        ),
        (vec![large, medium, small], [false, true, true]),
    ] {
        assert_eq!(made(11_980 << 10, &source, outputs).await, expected);
    }
}

#[tokio::test]
async fn nothing_fits() {
    let processor = ImageProcessor::new(Limits {
        max_job_memory: Some(8 << 20),
        ..Limits::default()
    })
    .unwrap();
    let job = |outputs| Job {
        outputs,
        max_pixels: 100_000_000,
    };
    let webp = wide(2000, OutputFormat::Webp);

    // Every output is too large, but decoding would fit. The pixels are damaged,
    // so decoding them would give another error.
    let mut source = to_png(&quarters(1000, 1000));
    source.truncate(100);
    let outputs = vec![
        wide(1000, OutputFormat::Webp),
        wide(1000, OutputFormat::Png),
    ];
    let result = processor.process(chunks(&source), job(outputs)).await;
    assert!(matches!(result, Err(Error::TooLarge(_))), "{result:?}");
    let small = vec![wide(10, OutputFormat::Jpeg)];
    let result = processor.process(chunks(&source), job(small)).await;
    assert!(matches!(result, Err(Error::InvalidImage(_))), "{result:?}");

    // The source is too large to decode, whatever is made of it.
    let source = to_png(&RgbImage::new(2000, 2000));
    let info = probe(&source).unwrap();
    for output in [webp, wide(1, OutputFormat::Jpeg)] {
        assert!(!processor.fits(&info, &output));
        let result = processor.process(chunks(&source), job(vec![output])).await;
        assert!(matches!(result, Err(Error::TooLarge(_))), "{result:?}");
    }
}

/// Just below and just above the limit, to the KiB.
#[tokio::test]
async fn fits_agrees_with_process() {
    let processor = |kib: u64| {
        ImageProcessor::new(Limits {
            max_jobs: 1,
            max_job_memory: Some(kib << 10),
            ..Limits::default()
        })
        .unwrap()
    };

    let transparent = rgba_to_png(&RgbaImage::from_pixel(300, 200, Rgba([9, 9, 9, 9])));
    let opaque = to_png(&quarters(300, 200));
    for (source, alpha) in [(opaque, false), (transparent, true)] {
        let info = probe(&source).unwrap();
        assert_eq!(info.alpha, alpha);

        for format in OutputFormat::ALL {
            // The second one needs less than decoding.
            for width in [300, 10] {
                let output = wide(width, format);
                // The first limit is refused, the second one is enough.
                let (mut low, mut high) = (2049, 64 << 10);
                while high - low > 1 {
                    let middle = (low + high) / 2;
                    match processor(middle).fits(&info, &output) {
                        true => high = middle,
                        false => low = middle,
                    }
                }
                for (limit, fits) in [(low, false), (high, true)] {
                    let job = Job {
                        outputs: vec![output.clone()],
                        max_pixels: 1_000_000,
                    };
                    let result = processor(limit).process(chunks(&source), job).await;
                    let context = format!("{format:?} {width} {alpha} {limit}: {result:?}");
                    match fits {
                        true => assert!(result.is_ok(), "{context}"),
                        false => {
                            assert!(matches!(result, Err(Error::TooLarge(_))), "{context}");
                        }
                    }
                }
            }
        }
    }

    let panorama = probe(&to_png(&RgbImage::new(17_000, 2))).unwrap();
    let full = |format| output(TransformConfig::default(), format);
    let processor = processor(64 << 10);
    assert!(!processor.fits(&panorama, &full(OutputFormat::Webp)));
    assert!(processor.fits(&panorama, &full(OutputFormat::Jpeg)));
    let invalid = Output {
        quality: Some(5),
        ..full(OutputFormat::Png)
    };
    assert!(!processor.fits(&panorama, &invalid));
}

// --------------------------------------------------------------- position

/// A crop to one quarter shows which part was kept.
#[tokio::test]
async fn cover_keeps_the_requested_part() {
    let source = to_png(&quarters(200, 200));

    for position in POSITIONS {
        // 200x200 with a wide box keeps 200x50, with a high one 50x200.
        for (width, height) in [(100, 25), (25, 100)] {
            let config = TransformConfig {
                position: Some(position),
                ..boxed(width, height, Fit::Cover)
            };
            let result = process(&source, png(config)).await.to_rgb8();
            let (top, bottom) = match position {
                Position::TopLeft | Position::Top | Position::TopRight => (0, 0),
                Position::BottomLeft | Position::Bottom | Position::BottomRight => (1, 1),
                _ => (0, 1),
            };
            let (left, right) = match position {
                Position::TopLeft | Position::Left | Position::BottomLeft => (0, 0),
                Position::TopRight | Position::Right | Position::BottomRight => (1, 1),
                _ => (0, 1),
            };
            // Only one direction is cropped, the other shows both halves.
            let (columns, rows) = if width > height {
                ((0, 1), (top, bottom))
            } else {
                ((left, right), (0, 1))
            };

            for (x, column) in [(2, columns.0), (width - 3, columns.1)] {
                for (y, row) in [(2, rows.0), (height - 3, rows.1)] {
                    let expected = QUARTERS[column + 2 * row];
                    assert_close(&result.get_pixel(x, y).0, &expected, 2);
                }
            }
        }
    }
}

/// Without scaling, the crop has to be exact.
#[tokio::test]
async fn cropping_alone_does_not_change_pixels() {
    let source = RgbImage::from_fn(9, 6, |x, y| Rgb([x as u8 * 20, y as u8 * 30, 7]));
    let result = process(&to_png(&source), png(boxed(6, 6, Fit::Cover))).await;

    // 3 columns are free, rounded down on the left.
    assert_eq!(result.to_rgb8(), source.view(1, 0, 6, 6).to_image());
}

#[tokio::test]
async fn pad_places_the_image_and_fills_the_rest() {
    let source = to_png(&RgbImage::from_pixel(40, 40, Rgb(RED)));

    for (index, position) in POSITIONS.into_iter().enumerate() {
        let (x, y) = (index as u32 % 3 * 30, index as u32 / 3 * 30);
        let config = TransformConfig {
            position: Some(position),
            background: Background::Color(BLUE),
            ..boxed(100, 100, Fit::Pad)
        };
        let result = process(&source, png(config)).await.to_rgb8();
        for (px, py, pixel) in result.enumerate_pixels() {
            let inside = (x..x + 40).contains(&px) && (y..y + 40).contains(&py);
            assert_eq!(pixel.0, if inside { RED } else { BLUE }, "{position:?}");
        }
    }
}

// ------------------------------------------------------------ orientation

#[tokio::test]
async fn every_orientation_gives_the_same_picture() {
    let upright = quarters(120, 80);
    let cover = TransformConfig {
        position: Some(Position::TopRight),
        ..boxed(40, 40, Fit::Cover)
    };
    let expected = process(&to_png(&upright), png(cover.clone())).await;

    for orientation in 1..=8 {
        // The picture as a camera would store it: turned the other way.
        let image = DynamicImage::from(upright.clone());
        let stored = match orientation {
            1 => image,
            2 => image.fliph(),
            3 => image.rotate180(),
            4 => image.flipv(),
            5 => image.rotate90().fliph(),
            6 => image.rotate270(),
            7 => image.rotate270().fliph(),
            _ => image.rotate90(),
        }
        .to_rgb8();

        let mut as_png = Vec::new();
        let mut encoder = PngEncoder::new(&mut as_png);
        encoder.set_exif_metadata(exif(orientation)).unwrap();
        stored.write_with_encoder(encoder).unwrap();

        let mut as_jpeg = Vec::new();
        let mut encoder = JpegEncoder::new_with_quality(&mut as_jpeg, 100);
        encoder.set_exif_metadata(exif(orientation)).unwrap();
        stored.write_with_encoder(encoder).unwrap();

        let mut as_webp = Vec::new();
        let mut encoder = WebPEncoder::new_lossless(&mut as_webp);
        encoder.set_exif_metadata(exif(orientation)).unwrap();
        stored.write_with_encoder(encoder).unwrap();

        for (data, tolerance) in [(as_png, 0), (as_jpeg, 4), (as_webp, 0)] {
            let info = probe(&data).unwrap();
            assert_eq!((info.width, info.height), (120, 80), "{orientation}");

            let result = process(&data, png(TransformConfig::default())).await;
            assert_quarters(&result, tolerance);
            if tolerance == 0 {
                assert_eq!(result.to_rgb8(), upright, "{orientation}");
                assert_eq!(process(&data, png(cover.clone())).await, expected);
            }
        }
    }
}

// ----------------------------------------------------------------- colors

/// The expected values come from Little CMS and the profile of an iPhone.
#[tokio::test]
async fn display_p3_becomes_srgb() {
    let colors = [
        ([200, 100, 50], [215, 93, 31]),
        ([50, 200, 100], [0, 204, 86]),
        ([100, 50, 200], [108, 47, 208]),
        ([128, 128, 128], [128, 128, 128]),
        ([220, 220, 180], [220, 220, 175]),
    ];
    let source = RgbImage::from_fn(5, 1, |x, _| Rgb(colors[x as usize].0));
    let profile = ColorProfile::new_display_p3().encode().unwrap();

    let mut data = Vec::new();
    let mut encoder = PngEncoder::new(&mut data);
    encoder.set_icc_profile(profile).unwrap();
    source.write_with_encoder(encoder).unwrap();

    let result = process(&data, png(TransformConfig::default()))
        .await
        .to_rgb8();
    for (pixel, (_, expected)) in result.pixels().zip(colors) {
        assert_close(&pixel.0, &expected, 2);
    }
}

#[tokio::test]
async fn unusual_pixels_are_converted() {
    let original = || png(TransformConfig::default());

    for (name, tolerance) in [
        ("cmyk.jpg", 6),
        ("progressive.jpg", 6),
        ("palette.png", 0),
        ("small.heic", 8),
    ] {
        assert_quarters(&process(&fixture(name), original()).await, tolerance);
    }

    // The first color of this palette is transparent.
    let result = process(&fixture("palette_transparent.png"), original()).await;
    let transparent = result
        .to_rgba8()
        .pixels()
        .filter(|pixel| pixel[3] == 0)
        .count();
    assert_eq!(transparent, 32 * 32 / 4);

    // A vertical gradient of transparency.
    let result = process(&fixture("alpha.heic"), original()).await.to_rgba8();
    assert_eq!(result.dimensions(), (64, 48));
    assert!(result.get_pixel(5, 1)[3] < 20);
    assert!(result.get_pixel(5, 46)[3] > 235);
    assert_close(&result.get_pixel(48, 36).0[..3], &WHITE, 8);

    let mut gray_jpeg = Vec::new();
    JpegEncoder::new_with_quality(&mut gray_jpeg, 100)
        .encode(&[90; 64], 8, 8, ExtendedColorType::L8)
        .unwrap();
    let mut deep_png = Vec::new();
    let samples: Vec<u8> = [90u16 * 257, 10 * 257, 200 * 257, 128 * 257]
        .into_iter()
        .flat_map(u16::to_ne_bytes)
        .collect();
    PngEncoder::new(&mut deep_png)
        .write_image(&samples, 1, 1, ExtendedColorType::Rgba16)
        .unwrap();

    let gray = process(&gray_jpeg, original()).await.to_rgb8();
    assert!(gray.pixels().all(|pixel| pixel.0 == [90; 3]));
    let deep = process(&deep_png, original()).await.to_rgba8();
    assert_eq!(deep.get_pixel(0, 0).0, [90, 10, 200, 128]);
}

#[tokio::test]
async fn animations_give_their_first_frame() {
    let mut data = Vec::new();
    let mut encoder = GifEncoder::new(&mut data);
    for color in [RED, BLUE] {
        let [r, g, b] = color;
        let frame = RgbaImage::from_pixel(16, 16, Rgba([r, g, b, 255]));
        encoder.encode_frame(image::Frame::new(frame)).unwrap();
    }
    drop(encoder);

    let result = process(&data, png(TransformConfig::default()))
        .await
        .to_rgb8();
    assert!(result.pixels().all(|pixel| pixel.0 == RED));
}

// ----------------------------------------------------------- transparency

#[tokio::test]
async fn transparency_is_kept_or_replaced() {
    // Left half opaque, right half invisible.
    let source = RgbaImage::from_fn(64, 64, |x, _| match x {
        0..32 => Rgba([200, 30, 40, 255]),
        _ => Rgba([0, 0, 0, 0]),
    });
    let data = rgba_to_png(&source);
    let background = |background| TransformConfig {
        background,
        ..Default::default()
    };

    for format in [OutputFormat::Png, OutputFormat::Webp] {
        let config = background(Background::Color(BLUE));
        let result = process(&data, output(config, format)).await.to_rgba8();
        assert_eq!(result.get_pixel(48, 32)[3], 0, "{format:?}");
        assert_eq!(result.get_pixel(16, 32)[3], 255);
        assert_close(&result.get_pixel(16, 32).0[..3], &RED, 6);
    }

    for (color, expected) in [
        (Background::Color(BLUE), BLUE),
        (Background::Transparent, [255; 3]),
        (Background::default(), [255; 3]),
    ] {
        let result = process(&data, output(background(color), OutputFormat::Jpeg)).await;
        let result = result.to_rgb8();
        assert_close(&result.get_pixel(56, 32).0, &expected, 6);
        assert_close(&result.get_pixel(8, 32).0, &RED, 6);
    }
}

#[tokio::test]
async fn an_unused_alpha_channel_is_removed() {
    let source = DynamicImage::from(quarters(60, 60));
    let data = rgba_to_png(&source.to_rgba8());

    let result = process(&data, png(TransformConfig::default())).await;
    assert_eq!(result, source);
}

#[tokio::test]
async fn margins_can_be_transparent() {
    let source = to_png(&RgbImage::from_pixel(32, 16, Rgb(RED)));
    let config = TransformConfig {
        background: Background::Transparent,
        ..boxed(32, 32, Fit::Pad)
    };

    let kept = process(&source, png(config.clone())).await.to_rgba8();
    assert_eq!(kept.get_pixel(16, 2)[3], 0);
    assert_eq!(kept.get_pixel(16, 16).0, [200, 30, 40, 255]);

    let replaced = process(&source, output(config, OutputFormat::Jpeg)).await;
    assert_close(&replaced.to_rgb8().get_pixel(16, 2).0, &[255; 3], 6);
}

/// Invisible pixels of the file are black. If they took part in the resize, the
/// edges of the bright shape would become darker.
#[tokio::test]
async fn resizing_leaves_no_dark_edges() {
    let data = testdata("transparent.png");
    let source = image::load_from_memory(&data).unwrap().to_rgba8();
    let visible = |image: &RgbaImage, min_alpha| {
        image
            .pixels()
            .filter(|pixel| pixel[3] >= min_alpha)
            .map(|pixel| pixel.0[..3].iter().map(|&sample| u32::from(sample)).sum())
            .min()
            .unwrap()
    };
    let darkest: u32 = visible(&source, 16);

    for width in [100, 37] {
        let config = TransformConfig {
            width: Some(width),
            ..Default::default()
        };
        let result = process(&data, png(config)).await.to_rgba8();
        let after: u32 = visible(&result, 16);
        assert!(
            after + 60 >= darkest,
            "{after} is much darker than {darkest}"
        );
    }
}

// ---------------------------------------------------------- damaged files

fn small_files() -> Vec<(&'static str, Vec<u8>)> {
    let photo = image::load_from_memory(&testdata("rotated.jpg"))
        .unwrap()
        .thumbnail(150, 150);
    let transparent = image::load_from_memory(&testdata("transparent.png"))
        .unwrap()
        .thumbnail(100, 100);
    let encoded = |image: &DynamicImage, format| {
        let mut data = io::Cursor::new(Vec::new());
        image.write_to(&mut data, format).unwrap();
        data.into_inner()
    };
    let lossy = |image: &DynamicImage| {
        let options = oxideav_webp::EncodeOptions::default().with_quality(80.0);
        let (width, height) = image.dimensions();
        oxideav_webp::encode_rgba8(width, height, &image.to_rgba8(), &options).unwrap()
    };

    vec![
        ("jpeg", encoded(&photo, image::ImageFormat::Jpeg)),
        ("progressive jpeg", fixture("progressive.jpg")),
        ("cmyk jpeg", fixture("cmyk.jpg")),
        ("png", encoded(&photo, image::ImageFormat::Png)),
        ("palette png", fixture("palette.png")),
        (
            "gif",
            encoded(
                &DynamicImage::from(photo.to_rgba8()),
                image::ImageFormat::Gif,
            ),
        ),
        ("lossless webp", encoded(&photo, image::ImageFormat::WebP)),
        ("lossy webp", lossy(&photo)),
        ("transparent webp", lossy(&transparent)),
        ("heic", fixture("small.heic")),
        ("transparent heic", fixture("alpha.heic")),
        ("tiff", fixture("tiff/lzw_strips.tif")),
        ("tiff of tiles", fixture("tiff/lzw_big_tiles_rgba16.tif")),
        (
            "tiff of planes",
            fixture("tiff/deflate_planar_tiles_cmyk.tif"),
        ),
        ("jpeg in tiff", fixture("tiff/jpeg_tiles.tif")),
    ]
}

/// Only the errors that blame the file.
#[track_caller]
fn assert_refused(name: &str, result: Result<Vec<Vec<u8>>, Error>) {
    match result {
        Err(Error::InvalidImage(_) | Error::TooLarge(_) | Error::UnsupportedFormat) => {}
        Err(err) => panic!("{name}: {err:?}"),
        Ok(_) => panic!("{name} was accepted"),
    }
}

fn preview() -> Vec<Output> {
    let config = TransformConfig {
        width: Some(20),
        ..Default::default()
    };
    vec![png(config)]
}

#[tokio::test]
async fn truncated_files_are_refused() {
    for (name, data) in small_files() {
        try_encode(&data, preview()).await.unwrap();

        for part in 0..16 {
            let len = data.len() * part / 16;
            let result = try_encode(&data[..len], preview()).await;
            assert_refused(&format!("{name}, {part}/16"), result);
        }
    }
}

/// Only the signature is right. With the whole header, random data can be a
/// valid lossy WebP: its arithmetic coding gives every bit a meaning.
#[tokio::test]
async fn random_data_is_refused() {
    let mut random = Random(1);
    for (name, data) in small_files() {
        for keep in [12, 16] {
            let mut data = data.clone();
            data[keep..].fill_with(|| random.next() as u8);
            assert_refused(
                &format!("{name}, {keep} bytes"),
                try_encode(&data, preview()).await,
            );
        }
    }
}

/// Some damage is not noticed, but it must never panic outside, hang or end the
/// process.
#[tokio::test]
async fn damaged_files_do_no_harm() {
    let mut random = Random(2);
    for (name, data) in small_files() {
        for _ in 0..60 {
            let mut data = data.clone();
            for _ in 0..=random.next() % 4 {
                let position = random.next() as usize % data.len();
                data[position] = random.next() as u8;
            }
            if let Err(err) = try_encode(&data, preview()).await {
                assert_refused(name, Err(err));
            }
        }
    }
}

struct Random(u64);

impl Random {
    fn next(&mut self) -> u64 {
        self.0 = self
            .0
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        self.0 >> 33
    }
}

/// The header promises a huge picture, the file has none.
#[tokio::test]
async fn huge_dimensions_are_refused_before_decoding() {
    let mut data = to_png(&RgbImage::new(1, 1));
    data[16..24].copy_from_slice(&[0, 0, 0xff, 0xff, 0, 0, 0xff, 0xff]);
    assert_refused("without checksum", try_encode(&data, preview()).await);

    let gif = b"GIF89a\xff\xff\xff\xff\0\0\0,\0\0\0\0\xff\xff\xff\xff\0\x02\x02D\x01\0;";
    let info = probe(gif).unwrap();
    assert_eq!((info.width, info.height), (65535, 65535));
    let result = try_encode(gif, preview()).await;
    assert!(matches!(result, Err(Error::TooLarge(_))), "{result:?}");

    // The screen is small, but the picture on it is not.
    let gif = b"GIF89a\x01\0\x01\0\0\0\0,\0\0\0\0\xff\xff\xff\xff\0\x02\x02D\x01\0;";
    let result = try_encode(gif, preview()).await;
    assert!(matches!(result, Err(Error::TooLarge(_))), "{result:?}");
}

// --------------------------------------------------------------- metadata

#[tokio::test]
async fn metadata_never_gets_into_results() {
    let contains = |data: &[u8], text: &[u8]| data.windows(text.len()).any(|part| part == text);
    let small = || TransformConfig {
        width: Some(200),
        ..Default::default()
    };

    for (name, markers) in [
        (
            "rotated.jpg",
            &[&b"MOXYD-TEST-"[..], b"Exif", b"http://ns.adobe.com"][..],
        ),
        ("iphone.heic", &[b"Exif", b"Apple"]),
        ("screenshot.png", &[b"iCCP", b"eXIf", b"XML:com.adobe.xmp"]),
    ] {
        let data = testdata(name);
        assert!(
            contains(&data, markers[0]),
            "{name} has no metadata to remove"
        );

        let mut outputs = OutputFormat::ALL
            .map(|format| output(small(), format))
            .to_vec();
        if name == "rotated.jpg" {
            let original = |format| output(TransformConfig::default(), format);
            outputs.extend(OutputFormat::ALL.map(original));
        }
        for result in try_encode(&data, outputs).await.unwrap() {
            for marker in markers.iter().copied().chain([
                &b"ICC_PROFILE"[..],
                b"ICCP",
                b"iCCP",
                b"EXIF",
                b"eXIf",
                b"XMP ",
            ]) {
                assert!(!contains(&result, marker), "{name}: {marker:?}");
            }
        }
    }
}

// ------------------------------------------------------------ real photos

#[tokio::test]
async fn real_photos_go_through_every_format() {
    for (name, format, size) in [
        ("detailed.jpg", SourceFormat::Jpeg, (3000, 4000)),
        ("smooth.jpg", SourceFormat::Jpeg, (3000, 4000)),
        ("rotated.jpg", SourceFormat::Jpeg, (900, 1200)),
        ("iphone.heic", SourceFormat::Heic, (4284, 5712)),
        ("screenshot.png", SourceFormat::Png, (3248, 2122)),
        ("transparent.png", SourceFormat::Png, (256, 256)),
    ] {
        let data = testdata(name);
        assert_eq!(detect(&data[..64]), Some(format), "{name}");
        let info = probe(&data).unwrap();
        assert_eq!((info.width, info.height), size, "{name}");

        let config = TransformConfig {
            width: Some(400),
            ..Default::default()
        };
        let outputs = OutputFormat::ALL.map(|format| output(config.clone(), format));
        let results = try_encode(&data, outputs.to_vec()).await.unwrap();

        // All formats show the same picture.
        let white = |data: &[u8]| {
            let image = image::load_from_memory(data).unwrap().to_rgba8();
            let flat = image.pixels().flat_map(|pixel| {
                let alpha = f64::from(pixel[3]) / 255.0;
                pixel.0[..3]
                    .iter()
                    .map(|&sample| f64::from(sample) * alpha + 255.0 * (1.0 - alpha))
                    .collect::<Vec<_>>()
            });
            flat.collect::<Vec<f64>>()
        };
        let lossless = white(&results[1]);
        for lossy in [&results[0], &results[2]] {
            let pixels = white(lossy);
            let differences = pixels.iter().zip(&lossless).map(|(a, b)| (a - b).abs());
            let mean = differences.sum::<f64>() / pixels.len() as f64;
            assert!(mean < 4.0, "{name}: {mean}");
        }
    }
}

// -------------------------------------------------------------------- jobs

#[tokio::test]
async fn outputs_share_steps_but_keep_their_index() {
    let size = |width| TransformConfig {
        width: Some(width),
        ..Default::default()
    };
    // 100, 50 and 100 again.
    let outputs = vec![
        output(size(100), OutputFormat::Webp),
        output(size(50), OutputFormat::Png),
        output(size(100), OutputFormat::Jpeg),
    ];
    let results = try_encode(&to_png(&quarters(200, 200)), outputs)
        .await
        .unwrap();

    let formats: Vec<_> = results.iter().map(|data| detect(data)).collect();
    let expected = [SourceFormat::Webp, SourceFormat::Png, SourceFormat::Jpeg];
    assert_eq!(formats, expected.map(Some));
}

#[tokio::test]
async fn refuses_invalid_jobs() {
    let source = to_png(&quarters(100, 100));
    let run = |outputs, max_pixels| {
        let job = Job {
            outputs,
            max_pixels,
        };
        let input = chunks(&source);
        async move { processor().process(input, job).await.unwrap_err() }
    };
    let original = TransformConfig::default;

    assert!(matches!(run(vec![], 10_000).await, Error::InvalidConfig(_)));
    assert!(matches!(
        run(vec![png(original())], 9_999).await,
        Error::TooLarge(_)
    ));
    for (config, format, quality) in [
        (original(), OutputFormat::Png, Some(80)),
        (original(), OutputFormat::Jpeg, Some(0)),
        (original(), OutputFormat::Webp, Some(101)),
        (boxed(0, 10, Fit::Cover), OutputFormat::Png, None),
    ] {
        let output = Output {
            transform: config,
            format,
            quality,
            tiles: None,
        };
        assert!(matches!(
            run(vec![output], 10_000).await,
            Error::InvalidConfig(_)
        ));
    }

    let result = try_encode(b"<svg xmlns='http://www.w3.org/2000/svg'/>", preview()).await;
    assert!(matches!(result, Err(Error::UnsupportedFormat)));
    let result = try_encode(b"", preview()).await;
    assert!(matches!(result, Err(Error::UnsupportedFormat)));
}

#[tokio::test]
async fn an_image_that_never_fits_into_memory_is_too_large() {
    let processor = ImageProcessor::new(Limits {
        max_memory: 20 << 20,
        ..Limits::default()
    })
    .unwrap();
    let job = Job {
        outputs: preview(),
        max_pixels: u64::MAX,
    };
    let result = processor
        .process(chunks(&testdata("smooth.jpg")), job)
        .await;
    assert!(matches!(result, Err(Error::TooLarge(_))), "{result:?}");
}

#[tokio::test]
async fn a_failed_input_keeps_its_error_and_frees_the_queue() {
    let processor = ImageProcessor::new(Limits {
        max_queue: 1,
        ..Limits::default()
    })
    .unwrap();
    let job = || Job {
        outputs: preview(),
        max_pixels: u64::MAX,
    };

    // The only place is taken while an upload is still running.
    let mut slow = Box::pin(processor.process(stream::pending(), job()));
    assert!(futures::poll!(&mut slow).is_pending());
    let refused = processor.clone().process(stream::empty(), job()).await;
    assert!(matches!(refused, Err(Error::Busy)));
    drop(slow);

    let broken = stream::iter([
        Ok(Bytes::from_static(b"\x89PNG")),
        Err(BoxError::from("limit of the bucket")),
    ]);
    let Err(Error::Input(source)) = processor.process(broken, job()).await else {
        panic!("expected an input error");
    };
    assert_eq!(source.to_string(), "limit of the bucket");

    let source = to_png(&quarters(10, 10));
    processor.process(chunks(&source), job()).await.unwrap();
}

/// Many jobs at once, more than fit into memory.
#[tokio::test(flavor = "multi_thread")]
async fn parallel_jobs_all_finish() {
    let processor = ImageProcessor::new(Limits {
        max_jobs: 3,
        max_memory: 12 << 20,
        ..Limits::default()
    })
    .unwrap();
    let source = to_png(&quarters(600, 600));

    let jobs = (0..16).map(|_| {
        let job = Job {
            outputs: preview(),
            max_pixels: u64::MAX,
        };
        let (processor, input) = (processor.clone(), chunks(&source));
        tokio::spawn(async move {
            let processed = processor.process(input, job).await?;
            // The results do not depend on the processor any more.
            drop(processor);
            processed.images.try_collect::<Vec<_>>().await
        })
    });
    for result in futures::future::join_all(jobs).await {
        assert_eq!(result.unwrap().unwrap().len(), 1);
    }
}

/// Otherwise the same file would have other contents on another server.
#[tokio::test]
async fn threads_do_not_change_the_result() {
    // Transparency is encoded in another way.
    for name in ["iphone.heic", "transparent.png"] {
        let make = async |threads| {
            let processor = ImageProcessor::new(Limits {
                max_jobs: 8,
                max_job_threads: Some(threads),
                max_memory: 2 << 30,
                ..Limits::default()
            });
            let job = Job {
                outputs: vec![Output {
                    transform: TransformConfig {
                        width: Some(512),
                        ..Default::default()
                    },
                    format: OutputFormat::Webp,
                    quality: None,
                    tiles: None,
                }],
                max_pixels: u64::MAX,
            };
            let input = chunks(&testdata(name));
            let processed = processor.unwrap().process(input, job).await.unwrap();
            let image = processed.images.boxed().next().await.unwrap().unwrap();
            image.body.try_collect::<Vec<_>>().await.unwrap().concat()
        };
        let one = make(1).await;
        for threads in [2, 8] {
            assert!(make(threads).await == one, "{name} on {threads} threads");
        }
    }
}

// ------------------------------------------------------------------ tiles

fn tiled(transform: TransformConfig, format: OutputFormat, size: u32) -> Output {
    Output {
        tiles: Some(size),
        ..output(transform, format)
    }
}

/// The file with all tiles, on so many threads.
async fn encode_tiles(data: &[u8], output: Output, threads: usize) -> Vec<u8> {
    let processor = ImageProcessor::new(Limits {
        max_jobs: 8,
        max_job_threads: Some(threads),
        max_memory: 2 << 30,
        ..Limits::default()
    });
    let planned = plan(&probe(data).unwrap(), &output).unwrap();
    let job = Job {
        outputs: vec![output],
        max_pixels: u64::MAX,
    };
    let processed = processor.unwrap().process(chunks(data), job).await.unwrap();
    let image = processed.images.boxed().next().await.unwrap().unwrap();
    assert_eq!((image.width, image.height), planned);
    let body = image.body.try_collect::<Vec<_>>().await.unwrap().concat();
    assert_eq!(body.len() as u64, image.size);
    body
}

fn tile(file: &[u8], index: &TileIndex, z: u32, x: u32, y: u32) -> Option<DynamicImage> {
    let range = index.find(Tile { z, x, y })?;
    let data = &file[range.start as usize..range.end as usize];
    Some(image::load_from_memory(data).unwrap())
}

/// All tiles of a level next to each other.
fn put_together(file: &[u8], z: u32) -> RgbaImage {
    let index = TileIndex::read(file, file.len() as u64).unwrap();
    let size = index.tiles().size;
    let mut rows = Vec::new();
    for y in 0.. {
        let row: Vec<_> = (0..)
            .map_while(|x| tile(file, &index, z, x, y))
            .map(|tile| tile.to_rgba8())
            .collect();
        if row.is_empty() {
            break;
        }
        rows.push(row);
    }
    let width = rows[0].iter().map(|tile| tile.width()).sum();
    let height = rows.iter().map(|row| row[0].height()).sum();
    RgbaImage::from_fn(width, height, |x, y| {
        let tile = &rows[(y / size) as usize][(x / size) as usize];
        *tile.get_pixel(x % size, y % size)
    })
}

#[tokio::test]
async fn tiles_put_together_are_the_image() {
    for name in ["detailed.jpg", "transparent.png"] {
        let source = testdata(name);
        let width = || TransformConfig {
            width: Some(700),
            ..Default::default()
        };
        let whole = process(&source, png(width())).await.to_rgba8();
        let file = encode_tiles(&source, tiled(width(), OutputFormat::Png, 200), 2).await;

        let index = TileIndex::read(&file, file.len() as u64).unwrap();
        assert_eq!(index.format(), OutputFormat::Png);
        assert_eq!(
            (index.tiles().width, index.tiles().height),
            whole.dimensions()
        );
        let max_zoom = index.tiles().max_zoom();
        assert!(put_together(&file, max_zoom) == whole, "{name}");

        // Every smaller level shows the same picture.
        for z in 0..max_zoom {
            let level = put_together(&file, z);
            let shrink = 1 << (max_zoom - z);
            let (width, height) = whole.dimensions();
            let size = (width.div_ceil(shrink), height.div_ceil(shrink));
            assert_eq!(level.dimensions(), size, "{name}");
        }
        assert!(put_together(&file, 0).width() <= 200);
    }

    let file = encode_tiles(
        &to_png(&quarters(1000, 1000)),
        tiled(TransformConfig::default(), OutputFormat::Jpeg, 128),
        2,
    )
    .await;
    for z in 0..=3 {
        assert_quarters(&put_together(&file, z).into(), 5);
    }
}

#[tokio::test]
async fn threads_do_not_change_tiles() {
    for (name, format) in [
        ("detailed.jpg", OutputFormat::Webp),
        ("transparent.png", OutputFormat::Webp),
        ("transparent.png", OutputFormat::Jpeg),
    ] {
        let source = testdata(name);
        let make = |threads| {
            let config = TransformConfig {
                width: Some(1000),
                ..Default::default()
            };
            encode_tiles(&source, tiled(config, format, 256), threads)
        };
        let one = make(1).await;
        for threads in [2, 8] {
            assert!(make(threads).await == one, "{name} on {threads} threads");
        }
    }
}

#[tokio::test]
async fn tiles_have_no_limit_of_the_format() {
    let panorama = to_png(&RgbImage::from_pixel(17_000, 300, Rgb(RED)));
    let output = tiled(TransformConfig::default(), OutputFormat::Webp, 512);
    let file = encode_tiles(&panorama, output, 2).await;
    let tiles = TileIndex::read(&file, file.len() as u64).unwrap().tiles();
    assert_eq!(tiles, Tiles::new(512, (17_000, 300)));
    assert_eq!(put_together(&file, 6).dimensions(), (17_000, 300));
}

#[tokio::test]
async fn tiles_stay_within_both_sides() {
    let source = to_png(&quarters(1000, 500));
    for (width, height, expected) in [
        (Some(400), None, (400, 200)),
        (None, Some(100), (200, 100)),
        (Some(400), Some(100), (200, 100)),
        (Some(4000), Some(4000), (1000, 500)),
        (None, None, (1000, 500)),
    ] {
        let config = TransformConfig {
            width,
            height,
            ..Default::default()
        };
        let output = tiled(config, OutputFormat::Png, 128);
        let file = encode_tiles(&source, output, 1).await;
        let tiles = TileIndex::read(&file, file.len() as u64).unwrap().tiles();
        assert_eq!(tiles, Tiles::new(128, expected));
    }

    for (config, size) in [
        (TransformConfig::default(), 127),
        (TransformConfig::default(), 1025),
        (boxed(100, 100, Fit::Cover), 512),
    ] {
        let output = tiled(config, OutputFormat::Png, size);
        let result = try_encode(&source, vec![output]).await;
        assert!(matches!(result, Err(Error::InvalidConfig(_))), "{size}");
    }
}

// ------------------------------------------------------------ fingerprint

/// These values are in the names of stored files. If one of them changes, every
/// variant is made again: raise `PIPELINE_VERSION` only when that is wanted.
#[test]
fn fingerprints_are_fixed() {
    let config = |text: &str| serde_json::from_str::<TransformConfig>(text).unwrap();
    let print = |text: &str, format, quality| {
        fingerprint(&Output {
            transform: config(text),
            format,
            quality,
            tiles: None,
        })
    };
    use OutputFormat::{Jpeg, Png, Webp};

    let variants = [
        print("{}", Png, None),
        print("{}", Webp, Some(75)),
        print("{}", Webp, Some(76)),
        print("{}", Jpeg, Some(75)),
        print(r##"{"background": "#000000"}"##, Jpeg, Some(75)),
        print(r#"{"width": 800}"#, Webp, Some(75)),
        print(r#"{"width": 801}"#, Webp, Some(75)),
        print(r#"{"height": 800}"#, Webp, Some(75)),
        print(r#"{"width": 800, "enlarge": true}"#, Webp, Some(75)),
        print(r#"{"width": 800, "aspect": "16:9"}"#, Webp, Some(75)),
        print(
            r#"{"width": 800, "aspect": "16:9", "position": "top"}"#,
            Webp,
            Some(75),
        ),
        print(
            r#"{"width": 800, "aspect": "16:9", "fit": "inside"}"#,
            Webp,
            Some(75),
        ),
        print(
            r#"{"width": 800, "aspect": "16:9", "fit": "pad"}"#,
            Webp,
            Some(75),
        ),
        print(
            r#"{"width": 800, "aspect": "16:9", "fit": "pad", "background": "transparent"}"#,
            Webp,
            Some(75),
        ),
    ];
    let mut unique = variants.to_vec();
    unique.sort();
    unique.dedup();
    assert_eq!(unique.len(), variants.len(), "{variants:?}");

    assert_eq!(variants, EXPECTED);

    // Only what has an effect counts.
    let same = [
        r##"{"width": 800, "height": 450, "background": "#123456"}"##,
        r#"{"width": 800, "aspect": "16:9", "fit": "cover", "position": "center"}"#,
        r#"{"width": 800, "aspect": "16:9", "enlarge": false, "quality": {"webp": 9}}"#,
    ];
    for text in same {
        assert_eq!(print(text, Webp, Some(75)), variants[9], "{text}");
    }
    assert_eq!(print("{}", Webp, None), variants[1]);

    let tiles = |text: &str, format, size| {
        fingerprint(&Output {
            transform: config(text),
            format,
            quality: None,
            tiles: Some(size),
        })
    };
    let variants = [
        tiles("{}", Webp, 512),
        tiles("{}", Webp, 256),
        tiles("{}", Jpeg, 512),
        tiles(r#"{"width": 800}"#, Webp, 512),
    ];
    assert_eq!(variants, ["c7302a0a", "fb44f095", "d43e6bec", "84bed029"]);
}

const EXPECTED: [&str; 14] = [
    "0a8062e0", "91fcf5ca", "ac6bb4ab", "9e1c9e6f", "a59393a0", "7cf0f742", "8e2f76ad", "601cd19c",
    "90911ac9", "3b174e09", "8633aef4", "193b9fbb", "bb80539c", "2ad84e42",
];
