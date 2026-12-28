//! Measures the memory constants of section 4 of `SPEC.md`:
//!
//! ```sh
//! cargo bench -p moxyd_image --features internals --bench constants
//! ```
//!
//! A new constant is the highest value on real photos at 12 MP and above, plus
//! 10%. For results it is the highest at both sizes, because small pictures have
//! more details per pixel. `noise` only shows how much worse a hostile image can be.

mod support;

use moxyd_image::{
    OutputFormat,
    internals::{Image, Shape, decoder, encoder},
};
use support::{Counting, extra_files, file, measure, noise, picture, scaled, transparent};

#[global_allocator]
static ALLOCATOR: Counting = Counting;

const QUALITIES: [u8; 4] = [75, 85, 90, 100];

fn main() {
    // `cargo test --benches` only checks that it runs.
    let quick = !std::env::args().any(|arg| arg == "--bench");

    println!(
        "{:<18} {:<18} {:>10}  {:>8}  {:>8}  {:>12}  {:>6}  {:>5}",
        "codec", "image", "size", "constant", "measured", "result const", "result", "PSNR"
    );

    let mut files: Vec<_> = [
        "detailed.jpg",
        "smooth.jpg",
        "iphone.heic",
        "screenshot.png",
    ]
    .map(|name| (name.to_owned(), file(name)))
    .into();
    if quick {
        files = vec![("rotated.jpg".to_owned(), file("rotated.jpg"))];
    } else {
        files.extend(extra_files());
    }

    for (name, data) in &files {
        decode(name, data);
    }
    for (name, data) in &files {
        let image = picture(data);
        for (width, height) in [(1600, 1200), (4000, 3000)] {
            encode_all(name, &scaled(&image, width, height));
            if quick {
                return;
            }
        }
    }

    let photo = scaled(&picture(&files[0].1), 4000, 3000);
    encode_all("detailed + alpha", &transparent(&photo));
    encode_all("noise", &noise(Shape::new(3000, 4000, false)));
    encode_all("noise + alpha", &noise(Shape::new(3000, 4000, true)));
}

fn decode(name: &str, data: &[u8]) {
    let decoder = decoder(data).unwrap();
    let header = decoder.header(data).unwrap();
    let (decoded, peak) = measure(|| decoder.decode(data, 1).unwrap());
    let codec = format!("{:?} decode", decoder.format()).to_lowercase();
    print(&codec, name, decoded.image.shape(), header.memory, peak, "");
}

fn encode_all(name: &str, image: &Image) {
    for format in OutputFormat::ALL {
        if image.shape().alpha && !encoder(format).supports_alpha() {
            continue;
        }
        if format == OutputFormat::Png {
            encode(name, image, format, None);
            continue;
        }
        for quality in QUALITIES {
            encode(name, image, format, Some(quality));
        }
    }
}

fn encode(name: &str, image: &Image, format: OutputFormat, quality: Option<u8>) {
    let encoder = encoder(format);
    let shape = image.shape();
    let (encoded, peak) = measure(|| encoder.encode(image, quality, 1).unwrap());

    let quality_name = quality.map(|quality| format!(" {quality}"));
    let codec = format!("{format:?} encode{}", quality_name.unwrap_or_default()).to_lowercase();
    let result = format!(
        "{:>12.3}  {:>6.3}  {:>5.1}",
        encoder.result(shape, quality) as f64 / shape.pixels() as f64,
        encoded.len() as f64 / shape.pixels() as f64,
        psnr(
            image,
            &decoder(&encoded)
                .unwrap()
                .decode(&encoded, 1)
                .unwrap()
                .image
        ),
    );
    let estimate = encoder.memory(shape, quality);
    print(&codec, name, shape, estimate, peak, &result);
}

fn print(codec: &str, image: &str, shape: Shape, estimate: u64, peak: u64, result: &str) {
    let per_pixel = |bytes: u64| bytes as f64 / shape.pixels() as f64;
    println!(
        "{codec:<18} {image:<18} {:>10}  {:>8.1}  {:>8.2}  {result}",
        format!("{}x{}", shape.width, shape.height),
        per_pixel(estimate),
        per_pixel(peak),
    );
}

/// Over the colors, in decibels. Invisible pixels do not count.
fn psnr(before: &Image, after: &Image) -> f64 {
    let (from, to) = (before.shape().channels(), after.shape().channels());
    let (mut sum, mut count) = (0.0, 0u64);
    let pixels = before.data().chunks_exact(from);
    for (before, after) in pixels.zip(after.data().chunks_exact(to)) {
        if before.get(3) == Some(&0) {
            continue;
        }
        for (before, after) in before[..3].iter().zip(after) {
            sum += f64::from(before.abs_diff(*after)).powi(2);
            count += 1;
        }
    }
    10.0 * (255.0 * 255.0 * count as f64 / sum).log10()
}
