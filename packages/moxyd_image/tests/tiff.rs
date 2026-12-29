//! TIFF as a source, through the public API. `fixtures/tiff` has small files that
//! were written by `libtiff`, with the four colors of `QUARTERS`.

use std::{fs, path::Path};

use bytes::Bytes;
use futures::{StreamExt, TryStreamExt, stream};
use image::{DynamicImage, ImageEncoder, RgbaImage, codecs::jpeg::JpegEncoder};
use moxcms::ColorProfile;
use moxyd_image::{
    BoxError, Error, ImageInfo, ImageProcessor, Job, Limits, Output, OutputFormat, Probe,
    SourceFormat, TransformConfig,
    internals::tiff::{LONG, SHORT, Tiff},
    probe, probe_parts,
};

/// Top left, top right, bottom left, bottom right.
const QUARTERS: [[u8; 3]; 4] = [[200, 30, 40], [40, 180, 60], [30, 60, 190], [240, 240, 240]];

const BYTE: u16 = 1;
const UNDEFINED: u16 = 7;

fn fixture(name: &str) -> Vec<u8> {
    let folder = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/tiff");
    fs::read(folder.join(name)).unwrap()
}

async fn decode(data: &[u8]) -> Result<DynamicImage, Error> {
    let processor = ImageProcessor::new(Limits::default()).unwrap();
    let output = Output {
        transform: TransformConfig::default(),
        format: OutputFormat::Png,
        quality: None,
        tiles: None,
    };
    let job = Job {
        outputs: vec![output],
        max_pixels: 1_000_000,
    };
    let input = stream::iter([Ok::<_, BoxError>(Bytes::copy_from_slice(data))]);
    let mut processed = processor.process(input, job).await?;
    let image = processed.images.next().await.unwrap()?;
    let png: Vec<Bytes> = image.body.try_collect().await?;
    Ok(image::load_from_memory(&png.concat()).unwrap())
}

async fn rgba(data: &[u8]) -> RgbaImage {
    decode(data).await.unwrap().to_rgba8()
}

async fn rgb(data: &[u8]) -> Vec<u8> {
    decode(data).await.unwrap().to_rgb8().into_raw()
}

fn wide(samples: &[u16]) -> Vec<u8> {
    samples
        .iter()
        .flat_map(|sample| sample.to_le_bytes())
        .collect()
}

/// All pixels with different samples.
fn pattern(len: usize) -> Vec<u8> {
    (0..len).map(|index| (index * 7 % 251) as u8).collect()
}

#[tokio::test]
async fn files_of_libtiff() {
    let gray = QUARTERS.map(|[red, ..]| [red; 3]);
    for (name, expected, tolerance) in [
        ("lzw_strips.tif", QUARTERS, 0),
        ("lzw_planar_rgba.tif", QUARTERS, 0),
        ("lzw_big_tiles_rgba16.tif", QUARTERS, 0),
        ("deflate_big_endian_rgb16.tif", QUARTERS, 0),
        ("deflate_cmyk.tif", QUARTERS, 1),
        ("deflate_planar_tiles_cmyk.tif", QUARTERS, 1),
        ("packbits_gray.tif", gray, 0),
        ("jpeg_strips.tif", QUARTERS, 8),
        ("jpeg_tiles.tif", QUARTERS, 8),
        ("jpeg_rgb.tif", QUARTERS, 8),
        ("jpeg_gray.tif", gray, 8),
        ("jpeg_cmyk.tif", QUARTERS, 8),
    ] {
        let data = fixture(name);
        let info = probe(&data).unwrap();
        assert_eq!(info.format, SourceFormat::Tiff);
        assert_eq!((info.width, info.height), (40, 24), "{name}");
        assert_eq!(info.alpha, name.contains("rgba"), "{name}");

        let image = rgba(&data).await;
        for (x, y, pixel) in image.enumerate_pixels() {
            // JPEG mixes colors at the edges, also with what fills up a tile.
            if tolerance > 0 && (x.abs_diff(20) < 9 || y.abs_diff(12) < 9 || x > 34 || y > 20) {
                continue;
            }
            let expected = expected[(x / 20 + y / 12 * 2) as usize];
            let is_close = |(a, b): (&u8, &u8)| a.abs_diff(*b) <= tolerance;
            assert!(
                pixel.0.iter().zip(&expected).all(is_close),
                "{name}, {x}, {y}: {pixel:?}"
            );
            let alpha = if info.alpha && y >= 12 { 128 } else { 255 };
            assert_eq!(pixel.0[3], alpha, "{name}, {x}, {y}");
        }
    }
}

#[tokio::test]
async fn kinds_of_pixels() {
    let size = (2, 1);
    let extra = |tiff: Tiff, kind| tiff.tag(338, SHORT, &[kind]);
    let tiff =
        |photometric, samples, bits, data: &[u8]| Tiff::new(size, photometric, samples, bits, data);
    let deep = |samples: &[u16]| {
        wide(
            &samples
                .iter()
                .map(|sample| sample * 257)
                .collect::<Vec<_>>(),
        )
    };

    for (name, tiff, expected) in [
        (
            "gray",
            tiff(1, 1, 8, &[7, 90]),
            [[7, 7, 7, 255], [90, 90, 90, 255]],
        ),
        (
            "white is zero",
            tiff(0, 1, 8, &[0, 55]),
            [[255; 4], [200, 200, 200, 255]],
        ),
        (
            "white is zero, 16 bits",
            tiff(0, 1, 16, &deep(&[0, 55])),
            [[255; 4], [200, 200, 200, 255]],
        ),
        (
            "gray, 16 bits",
            tiff(1, 1, 16, &deep(&[7, 90])),
            [[7, 7, 7, 255], [90, 90, 90, 255]],
        ),
        (
            "gray with alpha",
            extra(tiff(1, 2, 8, &[7, 100, 90, 200]), 2),
            [[7, 7, 7, 100], [90, 90, 90, 200]],
        ),
        (
            "gray with something else",
            extra(tiff(1, 2, 8, &[7, 100, 90, 200]), 0),
            [[7, 7, 7, 255], [90, 90, 90, 255]],
        ),
        (
            "RGB, 16 bits",
            tiff(2, 3, 16, &deep(&[1, 2, 3, 4, 5, 6])),
            [[1, 2, 3, 255], [4, 5, 6, 255]],
        ),
        (
            "RGB with something else",
            extra(tiff(2, 4, 8, &[1, 2, 3, 9, 4, 5, 6, 9]), 0),
            [[1, 2, 3, 255], [4, 5, 6, 255]],
        ),
        (
            "RGBA without a description",
            tiff(2, 4, 8, &[1, 2, 3, 100, 4, 5, 6, 200]),
            [[1, 2, 3, 100], [4, 5, 6, 200]],
        ),
        (
            "premultiplied",
            extra(tiff(2, 4, 8, &[50, 0, 100, 128, 0, 0, 0, 0]), 1),
            [[100, 0, 199, 128], [0, 0, 0, 0]],
        ),
        (
            "CMYK, 16 bits",
            tiff(5, 4, 16, &deep(&[0, 255, 0, 0, 0, 0, 0, 155])),
            [[255, 0, 255, 255], [100, 100, 100, 255]],
        ),
        (
            "CMYK with alpha",
            extra(tiff(5, 5, 8, &[0, 255, 0, 0, 9, 0, 0, 0, 155, 99]), 2),
            [[255, 0, 255, 9], [100, 100, 100, 99]],
        ),
    ] {
        let image = rgba(&tiff.build()).await;
        assert_eq!(image.into_raw(), expected.as_flattened(), "{name}");
    }

    // One strip for every sample, with 16 bits.
    let mut planar = tiff(2, 3, 16, &[0; 12]).tag(284, SHORT, &[2]);
    planar.strips = [[1, 4], [2, 5], [3, 6]].map(|plane| deep(&plane)).into();
    assert_eq!(rgb(&planar.build()).await, [1, 2, 3, 4, 5, 6]);
}

#[tokio::test]
async fn strips() {
    let pixels = pattern(5 * 11 * 3);
    for rows in [1, 2, 4, 10, 11, 4_000_000_000] {
        let tiff = Tiff::rgb((5, 11), &pixels);
        let tiff = match rows {
            4_000_000_000 => tiff.tag(278, LONG, &[rows]),
            rows => tiff.rows_per_strip(rows),
        };
        assert_eq!(rgb(&tiff.build()).await, pixels, "{rows}");
        assert_eq!(rgb(&tiff.description_first().build()).await, pixels);
    }
}

#[tokio::test]
async fn orientation_and_profile() {
    let data = [10, 20, 30, 40, 50, 60];
    let turned = Tiff::rgb((2, 1), &data).tag(274, SHORT, &[6]).build();
    let info = probe(&turned).unwrap();
    assert_eq!((info.width, info.height), (1, 2));
    assert_eq!(rgb(&turned).await, data);
    let mirrored = Tiff::rgb((2, 1), &data).tag(274, SHORT, &[2]).build();
    assert_eq!(rgb(&mirrored).await, [40, 50, 60, 10, 20, 30]);

    let profile = ColorProfile::new_display_p3().encode().unwrap();
    let profile: Vec<u32> = profile.into_iter().map(u32::from).collect();
    let color = [200, 100, 50];
    let p3 = Tiff::rgb((1, 1), &color).tag(34675, UNDEFINED, &profile);
    let result = rgb(&p3.build()).await;
    assert!(result[0] > 205 && result[1] < 100, "{result:?}");
    // A damaged one is left out.
    let damaged = Tiff::rgb((1, 1), &color).tag(34675, UNDEFINED, &[1; 50]);
    assert_eq!(rgb(&damaged.build()).await, color);
}

/// The crate `tiff` would refuse it.
#[tokio::test]
async fn a_wide_jpeg() {
    let pixels = vec![120; 20_000 * 8 * 3];
    let mut jpeg = Vec::new();
    JpegEncoder::new_with_quality(&mut jpeg, 90)
        .write_image(&pixels, 20_000, 8, image::ExtendedColorType::Rgb8)
        .unwrap();
    let mut tiff = Tiff::new((20_000, 8), 6, 3, 8, &pixels).tag(259, SHORT, &[7]);
    tiff.strips = vec![jpeg];
    assert_eq!(rgb(&tiff.build()).await, pixels);
}

#[tokio::test]
async fn only_the_first_picture() {
    let mut data = Tiff::rgb((1, 1), &[1, 2, 3]).build();
    // The position of the next description follows after the tags of this one, of
    // which there are 8.
    let next = 8 + 3 + 2 + 12 * 8;
    let len = data.len() as u32;
    data[next..next + 4].copy_from_slice(&len.to_le_bytes());
    data.extend([0xff; 100]);
    assert_eq!(rgb(&data).await, [1, 2, 3]);
}

#[tokio::test]
async fn what_is_not_supported() {
    let tiff = || Tiff::rgb((2, 1), &[1, 2, 3, 4, 5, 6]);
    let gray = |photometric| Tiff::new((2, 1), photometric, 1, 8, &[1, 2]);
    for (name, data) in [
        // Raw photos of cameras, and previews.
        ("DNG", tiff().tag(50706, BYTE, &[1, 4, 0, 0]).build()),
        ("thumbnail", tiff().tag(254, LONG, &[1]).build()),
        ("sensor data", gray(32803).build()),
        ("palette", gray(3).build()),
        ("mask", gray(4).build()),
        ("Lab", Tiff::new((1, 1), 8, 3, 8, &[1, 2, 3]).build()),
        ("YCbCr without JPEG", tiff().tag(262, SHORT, &[6]).build()),
        ("old JPEG", tiff().tag(259, SHORT, &[6]).build()),
        ("LZMA", tiff().tag(259, SHORT, &[34925]).build()),
        ("ZSTD", fixture("zstd.tif")),
        ("fax", fixture("g4.tif")),
        ("1 bit", Tiff::new((8, 1), 1, 1, 1, &[1]).build()),
        ("32 bits", Tiff::new((1, 1), 1, 1, 32, &[1; 4]).build()),
        ("floats", tiff().tag(339, SHORT, &[3; 3]).build()),
        ("mixed", tiff().tag(258, SHORT, &[8, 8, 16]).build()),
        ("order of bits", tiff().tag(266, SHORT, &[2]).build()),
        (
            "other inks",
            Tiff::new((1, 1), 5, 4, 8, &[1; 4])
                .tag(332, SHORT, &[2])
                .build(),
        ),
        (
            "a predictor that the crate gets wrong",
            Tiff::new((1, 1), 2, 4, 8, &[1; 4])
                .tag(338, SHORT, &[0])
                .tag(317, SHORT, &[2])
                .build(),
        ),
    ] {
        let result = probe(&data);
        assert!(
            matches!(result, Err(Error::UnsupportedFormat)),
            "{name}: {result:?}"
        );
    }
    // By its first bytes.
    let mut canon = tiff().build();
    canon[8..10].copy_from_slice(b"CR");
    assert_eq!(moxyd_image::detect(&canon), None);
}

#[tokio::test]
async fn damaged_descriptions() {
    let tiff = || Tiff::rgb((2, 2), &pattern(12)).rows_per_strip(1);
    let cut = |by: usize| {
        let data = tiff().description_first().build();
        data[..data.len() - by].to_vec()
    };
    let twice = || {
        let mut tiff = tiff();
        tiff.tags.push((256, LONG, vec![3]));
        tiff.build()
    };
    for (name, data) in [
        ("no width", tiff().tag(256, LONG, &[0]).build()),
        (
            "wrong number of strips",
            tiff().tag(257, LONG, &[9]).build(),
        ),
        ("empty strips", tiff().tag(278, LONG, &[0]).build()),
        ("width as text", tiff().tag(256, 2, &[2; 4]).build()),
        ("two widths", twice()),
        (
            "more extra samples",
            tiff().tag(338, SHORT, &[0; 4]).build(),
        ),
        ("one byte is missing", cut(1)),
        ("a strip is missing", cut(7)),
    ] {
        let result = probe(&data);
        assert!(
            matches!(result, Err(Error::InvalidImage(_))),
            "{name}: {result:?}"
        );
    }

    // Only a part of the pixels, so it shows later.
    let mut short = Tiff::rgb((2, 2), &pattern(12));
    short.strips = vec![vec![1; 11]];
    let short = short.description_first().build();
    let result = decode(&short).await;
    assert!(matches!(result, Err(Error::InvalidImage(_))), "{result:?}");

    // Nothing is allocated for these.
    let huge = Tiff::rgb((1, 1), &[0; 3])
        .tag(256, LONG, &[u32::MAX])
        .tag(257, LONG, &[u32::MAX])
        .build();
    let result = decode(&huge).await;
    assert!(matches!(result, Err(Error::TooLarge(_))), "{result:?}");
    let one_pixel = Tiff::rgb((4000, 4000), &vec![0; 48_000_000])
        .tag(322, LONG, &[1])
        .tag(323, LONG, &[1]);
    let result = probe(&one_pixel.build());
    assert!(result.is_err(), "{result:?}");
}

/// Like an upload, which reads 64 KiB from the storage at a time.
fn in_parts(data: &[u8]) -> (Result<ImageInfo, Error>, usize) {
    let mut parts = Vec::new();
    loop {
        match probe_parts(data.len() as u64, &parts) {
            Ok(Probe::Done(info)) => return (Ok(info), parts.len()),
            Ok(Probe::Missing(position)) => {
                let start = position as usize;
                let end = data.len().min(start + (64 << 10));
                parts.push((position, Bytes::copy_from_slice(&data[start..end])));
            }
            Err(err) => return (Err(err), parts.len()),
        }
    }
}

#[test]
fn in_a_storage() {
    let size = (1000, 1000);
    let pixels = vec![0; 3_000_000];
    let first = Tiff::rgb(size, &pixels)
        .rows_per_strip(10)
        .description_first();
    let last = Tiff::rgb(size, &pixels).rows_per_strip(10);
    for (name, data, count) in [
        ("first", first.build(), 1),
        ("last", last.build(), 2),
        ("small", fixture("jpeg_tiles.tif"), 1),
    ] {
        let (info, parts) = in_parts(&data);
        assert_eq!(info.unwrap(), probe(&data).unwrap(), "{name}");
        assert_eq!(parts, count, "{name}");
    }

    let unsupported = Tiff::rgb((1, 1), &[0; 3]).tag(254, LONG, &[1]).build();
    let (result, _) = in_parts(&unsupported);
    assert!(matches!(result, Err(Error::UnsupportedFormat)));
    let data = last.build();
    let (result, _) = in_parts(&data[..data.len() - 1000]);
    assert!(matches!(result, Err(Error::InvalidImage(_))), "{result:?}");
    let (result, _) = in_parts(b"\x89PNG\r\n\x1a\n");
    assert!(matches!(result, Err(Error::UnsupportedFormat)));

    // Whoever gives parts that do not help does not get asked forever.
    let head = (0, Bytes::copy_from_slice(&data[..8]));
    let result = probe_parts(data.len() as u64, &vec![head; 16]);
    assert!(matches!(result, Err(Error::InvalidImage(_))), "{result:?}");
}
