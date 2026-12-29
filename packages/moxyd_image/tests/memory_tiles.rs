//! Like `memory`, for tiles. A test of its own, so that both can run at the same
//! time in two processes:
//!
//! ```sh
//! cargo test -p moxyd_image --features internals --test memory_tiles
//! ```

#[path = "../benches/support/mod.rs"]
mod support;

use moxyd_image::{
    Output, TransformConfig,
    internals::{Pipeline, estimate_decoded},
};
use support::{
    Counting, ENCODINGS, check, file, measure, on_threads, picture, scaled, transparent,
};

#[global_allocator]
static ALLOCATOR: Counting = Counting;

#[test]
fn estimates_match_the_real_peak() {
    let mut failures = Vec::new();
    // The photo that needs the most.
    let photo = scaled(&picture(&file("iphone.heic")), 2400, 1800);
    let shadow = transparent(&photo);
    for (name, image) in [("photo", &photo), ("transparent", &shadow)] {
        for (format, quality) in ENCODINGS {
            for size in [256, 1024] {
                let pipeline = Pipeline::new(&Output {
                    transform: TransformConfig::default(),
                    format,
                    quality,
                    tiles: Some(size),
                })
                .unwrap();
                on_threads(pipeline.parallel(image), |threads, more| {
                    let (_, peak) = measure(|| pipeline.encode(image, threads).unwrap());
                    let estimate = estimate_decoded(0, image.shape(), [&pipeline]) + more;
                    let name = format!(
                        "tiles of {size}, {name}, {format:?} {quality:?} on {threads} threads"
                    );
                    // Two tiles are seldom at their peak at the same time.
                    check(&mut failures, &name, estimate, peak, false);
                });
            }
        }
    }
    assert!(failures.is_empty(), "\n{}", failures.join("\n"));
}
