//! Shared by the benchmarks and the memory test: images and a counting
//! allocator.
#![allow(dead_code)]

use std::{
    alloc::{GlobalAlloc, Layout, System},
    borrow::Cow,
    env, fs,
    path::Path,
    sync::atomic::{AtomicUsize, Ordering::Relaxed},
};

use moxyd_image::{
    Fit, OutputFormat, Position, TransformConfig,
    internals::{Image, Orient, Parallel, Resize, Shape, Target, ToSrgb, Transform, decoder},
};

/// Counts the memory of the whole process. Sees only Rust allocations.
pub struct Counting;

static CURRENT: AtomicUsize = AtomicUsize::new(0);
static PEAK: AtomicUsize = AtomicUsize::new(0);

fn add(size: usize) {
    let current = CURRENT.fetch_add(size, Relaxed) + size;
    PEAK.fetch_max(current, Relaxed);
}

// SAFETY: everything is passed on to the system allocator. `realloc` keeps the
// default, which copies: the worst case of a growing buffer.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        add(layout.size());
        unsafe { System.alloc(layout) }
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        add(layout.size());
        unsafe { System.alloc_zeroed(layout) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        CURRENT.fetch_sub(layout.size(), Relaxed);
        unsafe { System.dealloc(ptr, layout) }
    }
}

/// Peak of `work`, including its result, above what was there before.
pub fn measure<T>(work: impl FnOnce() -> T) -> (T, u64) {
    let before = CURRENT.load(Relaxed);
    PEAK.store(before, Relaxed);
    let result = work();
    (result, (PEAK.load(Relaxed) - before) as u64)
}

pub fn file(name: &str) -> Vec<u8> {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("testdata")
        .join(name);
    fs::read(&path).unwrap_or_else(|err| panic!("{}: {err}", path.display()))
}

/// Own photos from `MOXYD_BENCH_IMAGES`, by file name.
pub fn extra_files() -> Vec<(String, Vec<u8>)> {
    let Some(dir) = env::var_os("MOXYD_BENCH_IMAGES") else {
        return vec![];
    };
    let mut files: Vec<_> = fs::read_dir(dir)
        .expect("MOXYD_BENCH_IMAGES is not a folder")
        .map(|entry| entry.unwrap())
        .filter(|entry| entry.file_type().unwrap().is_file())
        .map(|entry| {
            let name = entry.file_name().to_string_lossy().into_owned();
            (name, fs::read(entry.path()).unwrap())
        })
        .filter(|(_, data)| decoder(data).is_some())
        .collect();
    files.sort();
    files
}

/// Decoded, turned and in sRGB.
pub fn picture(data: &[u8]) -> Image {
    let decoded = decoder(data).unwrap().decode(data, 1).unwrap();
    let image = Orient(decoded.orientation)
        .apply(Cow::Owned(decoded.image))
        .unwrap();
    ToSrgb(decoded.profile).apply(image).unwrap().into_owned()
}

/// Scaled down until it fits into `width` × `height`, on its side if the
/// picture is upright.
pub fn scaled(image: &Image, width: u32, height: u32) -> Image {
    let (width, height) = match image.shape().width < image.shape().height {
        true => (height, width),
        false => (width, height),
    };
    let resize = Resize {
        target: Target::Box { width, height },
        fit: Fit::Inside,
        position: Position::Center,
        enlarge: false,
    };
    resize.apply(Cow::Borrowed(image)).unwrap().into_owned()
}

/// The worst case for every encoder. The same on every run.
pub fn noise(shape: Shape) -> Image {
    let mut state = 0x9e37_79b9_7f4a_7c15_u64;
    let data = (0..shape.bytes())
        .map(|_| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            (state >> 32) as u8
        })
        .collect();
    Image::new(shape, data).unwrap()
}

/// The picture with a soft transparent border, like a shadow.
pub fn transparent(image: &Image) -> Image {
    let shape = Shape::new(image.shape().width, image.shape().height, true);
    let mut data = Vec::with_capacity(shape.bytes() as usize);
    for (index, pixel) in image
        .data()
        .chunks_exact(image.shape().channels())
        .enumerate()
    {
        let (x, y) = (index as u32 % shape.width, index as u32 / shape.width);
        let edge = x.min(y).min(shape.width - 1 - x).min(shape.height - 1 - y);
        data.extend(&pixel[..3]);
        data.push(edge.min(255) as u8);
    }
    Image::new(shape, data).unwrap()
}

pub fn width(width: u32) -> TransformConfig {
    TransformConfig {
        width: Some(width),
        ..Default::default()
    }
}

// ------------------------------------------------------- estimates of memory

/// The estimate may be this much higher than the peak.
pub const MAX_WASTE: f64 = 1.5;
/// Below this, waste does not matter, and growing buffers make the peak jump.
pub const SMALL: u64 = 16 << 20;
pub const ENCODINGS: [(OutputFormat, Option<u8>); 8] = [
    (OutputFormat::Jpeg, Some(80)),
    (OutputFormat::Jpeg, Some(90)),
    (OutputFormat::Jpeg, Some(100)),
    (OutputFormat::Png, None),
    (OutputFormat::Webp, Some(75)),
    (OutputFormat::Webp, Some(85)),
    (OutputFormat::Webp, Some(90)),
    (OutputFormat::Webp, Some(100)),
];

/// `tight` also checks that the estimate does not waste memory.
pub fn check(failures: &mut Vec<String>, name: &str, estimate: u64, peak: u64, tight: bool) {
    let ratio = estimate as f64 / peak as f64;
    println!("{name}: estimate {estimate}, peak {peak}, ratio {ratio:.2}");
    if ratio < 1.0 {
        failures.push(format!(
            "{name}: peak {peak} exceeds the estimate {estimate}"
        ));
    } else if tight && ratio > MAX_WASTE && estimate > SMALL {
        failures.push(format!(
            "{name}: {estimate} is {ratio:.2} times the peak {peak}"
        ));
    }
}

/// Runs `test` on one thread, and on two if the codec can: the second one adds
/// the most. It also gets the memory for that.
pub fn on_threads(parallel: Parallel, mut test: impl FnMut(usize, u64)) {
    for threads in [1, 2] {
        if threads <= parallel.threads {
            test(threads, parallel.memory * (threads as u64 - 1));
        }
    }
}
