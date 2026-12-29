//! Many uploads into a slow storage, with a counting allocator. One test, so
//! that nothing else allocates at the same time:
//!
//! ```sh
//! cargo test -p moxyd_core --features internals --test memory
//! ```

mod support;

use std::sync::atomic::Ordering::Relaxed;

use futures::future::join_all;
use moxyd_core::{
    Core, Error,
    internals::{Action, Op, faults},
};
use support::{
    CURRENT, Counting, IMAGE_MEMORY, MIB, PEAK, REST, SLOW, SOURCE_MEMORY, UPLOADS, config, upload,
};
use tempfile::TempDir;

#[global_allocator]
static ALLOCATOR: Counting = Counting;

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn slow_storage_does_not_fill_the_memory() {
    let photo: &[u8] = include_bytes!("../../moxyd_image/testdata/smooth.jpg");
    let dir = TempDir::new().unwrap();
    let core = Core::new(config(&dir)).unwrap();
    upload(&core, photo, true).await.unwrap();

    let before = CURRENT.load(Relaxed);
    PEAK.store(before, Relaxed);
    faults(&core).set(|op, _| match op {
        Op::Write => Action::Wait(SLOW),
        _ => Action::Pass,
    });
    let results = join_all((0..UPLOADS).map(|i| upload(&core, photo, i % 2 == 0))).await;
    let peak = (PEAK.load(Relaxed) - before) as u64;

    let stored = results.iter().filter(|result| result.is_ok()).count();
    println!("{stored} of {UPLOADS} stored, peak {} MiB", peak / MIB);
    assert!(stored > 0);
    assert!(stored < UPLOADS);
    for err in results.into_iter().filter_map(Result::err) {
        assert!(matches!(err, Error::Busy), "{err}");
    }
    assert!(peak < SOURCE_MEMORY + IMAGE_MEMORY + REST, "{peak}");

    // Everything is given back.
    faults(&core).clear();
    for _ in 0..5 {
        upload(&core, photo, false).await.unwrap();
    }
    let after = CURRENT.load(Relaxed);
    assert!(after < before + MIB as usize, "{before} -> {after}");
}
