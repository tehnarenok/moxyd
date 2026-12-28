//! More threads for one step of a job.

use std::{iter, sync::Arc};

use moxyd_types::{metric, metrics::Counted};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use tracing::Span;

use super::units;
use crate::formats::Parallel;

/// Threads that a job may use besides its own. They are only taken while nobody
/// else waits for them, so many small images are as fast as without this.
pub struct Threads {
    /// With the own one.
    pub limit: usize,
    /// Gates 3 and 2 of `ImageProcessor`.
    pub jobs: Arc<Semaphore>,
    pub memory: Arc<Semaphore>,
}

/// Until this is dropped, nobody else gets them.
pub struct Borrowed(Vec<Helper>);

struct Helper {
    _job: OwnedSemaphorePermit,
    _memory: OwnedSemaphorePermit,
    _running: Counted,
}

impl Threads {
    /// Never waits, so whoever holds a thread and memory cannot block here. What
    /// is free now is taken. The number is written into the current span.
    pub fn borrow(&self, work: Parallel) -> Borrowed {
        let useful = work.threads.min(self.limit).saturating_sub(1);
        let memory = u32::try_from(units(work.memory)).unwrap_or(u32::MAX);
        let helper = || {
            Some(Helper {
                _job: self.jobs.clone().try_acquire_owned().ok()?,
                _memory: self.memory.clone().try_acquire_many_owned(memory).ok()?,
                _running: Counted::new(|change| metric!(counter.moxyd.image.running = change)),
            })
        };
        let borrowed = Borrowed(iter::from_fn(helper).take(useful).collect());
        Span::current().record("threads", borrowed.count() as i64);
        borrowed
    }
}

impl Borrowed {
    /// With the own one.
    pub fn count(&self) -> usize {
        1 + self.0.len()
    }
}
