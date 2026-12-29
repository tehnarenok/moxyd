//! Uploads of a TIFF that is larger than all memory that they may take. A test of
//! its own, like `memory`:
//!
//! ```sh
//! cargo test -p moxyd_core --features internals --test memory_tiff
//! ```

mod support;

use std::sync::atomic::Ordering::Relaxed;

use bytes::Bytes;
use futures::stream;
use moxyd_core::{Core, Mode};
use support::{CURRENT, Counting, MIB, PEAK, config, upload_stream};
use tempfile::TempDir;

#[global_allocator]
static ALLOCATOR: Counting = Counting;

const SIDE: u32 = 6000;
const SIZE: u64 = SIDE as u64 * SIDE as u64 * 3;
/// Buffers of the storage and everything else. Does not depend on the file.
const REST: u64 = 24 * MIB;

/// Pixels of one strip, and after them what describes them.
fn description() -> Vec<u8> {
    let mut data = 9u16.to_le_bytes().to_vec();
    let mut tag = |tag: u16, kind: u16, count: u32, value: u32| {
        data.extend(tag.to_le_bytes());
        data.extend(kind.to_le_bytes());
        data.extend(count.to_le_bytes());
        data.extend(value.to_le_bytes());
    };
    let bits = 8 + SIZE as u32 + 2 + 9 * 12 + 4;
    tag(256, 4, 1, SIDE);
    tag(257, 4, 1, SIDE);
    tag(258, 3, 3, bits);
    tag(259, 3, 1, 1);
    tag(262, 3, 1, 2);
    tag(273, 4, 1, 8);
    tag(277, 3, 1, 3);
    tag(278, 4, 1, SIDE);
    tag(279, 4, 1, SIZE as u32);
    data.extend([0; 4]);
    data.extend([8, 0, 8, 0, 8, 0]);
    data
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_large_file_does_not_fill_the_memory() {
    let dir = TempDir::new().unwrap();
    let mut config = config(&dir);
    let images = config.buckets.get_mut("photos").unwrap().images.as_mut();
    let images = images.unwrap();
    images.max_size = moxyd_core::SourceLimit::new(|format| match format {
        moxyd_image::SourceFormat::Tiff => SIZE + MIB,
        _ => 4 * MIB,
    });
    images.variants.get_mut("large").unwrap().mode = Mode::Lazy;
    config.limits.source_memory = SIZE + 2 * MIB;
    let core = Core::new(config).unwrap();

    let before = CURRENT.load(Relaxed);
    PEAK.store(before, Relaxed);
    const PART: u64 = 64 << 10;
    let parts = SIZE.div_ceil(PART);
    let start = [b"II*\0".to_vec(), (8 + SIZE as u32).to_le_bytes().to_vec()].concat();
    let pixels = (0..parts).map(|part| vec![part as u8; PART.min(SIZE - part * PART) as usize]);
    // Allocated one after the other, as they arrive from a network.
    let body = std::iter::once(start)
        .chain(pixels)
        .chain(std::iter::once(description()))
        .map(|part| Ok(Bytes::from(part)));
    upload_stream(&core, None, stream::iter(body))
        .await
        .unwrap();
    let peak = (PEAK.load(Relaxed) - before) as u64;
    println!("{} MiB stored, peak {} MiB", SIZE / MIB, peak / MIB);
    assert!(peak < REST, "{peak}");
}
