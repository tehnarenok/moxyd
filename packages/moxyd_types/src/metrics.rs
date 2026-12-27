//! What crates need to record metrics. They are events of `tracing` with fields
//! such as `monotonic_counter.moxyd.upload.count`. A subscriber can turn them
//! into metrics, for example `tracing_opentelemetry::MetricsLayer`.
//!
//! All names are in the spec of `moxyd_cli`, section 6.

use std::time::Duration;

/// Target of all of them. They are at `trace`, so that they are not in the log.
pub const TARGET: &str = "moxyd::metrics";

/// `metric!(histogram.moxyd.image.decode_ms = 12.5, format)`. The other fields
/// become attributes: only values of which there are few, such as names in the
/// config, never an id or a path. Needs `tracing` in the crate that uses it.
#[macro_export]
macro_rules! metric {
    ($($fields:tt)+) => {
        ::tracing::event!(
            target: $crate::metrics::TARGET,
            ::tracing::Level::TRACE,
            $($fields)+
        )
    };
}

/// For histograms: their usual buckets fit milliseconds, but not seconds.
pub fn millis(duration: Duration) -> f64 {
    duration.as_secs_f64() * 1000.0
}

/// Counts something as long as it exists. The function gets 1 now, and -1 when
/// this is dropped, also after a panic.
#[derive(Debug)]
pub struct Counted(fn(i64));

impl Counted {
    pub fn new(change: fn(i64)) -> Self {
        change(1);
        Self(change)
    }
}

impl Drop for Counted {
    fn drop(&mut self) {
        (self.0)(-1);
    }
}

#[cfg(test)]
mod tests {
    use std::{cell::Cell, panic::catch_unwind};

    use super::*;

    #[test]
    fn counted_until_it_is_dropped() {
        thread_local!(static COUNT: Cell<i64> = const { Cell::new(0) });
        let count = || COUNT.get();
        let new = || Counted::new(|change| COUNT.set(COUNT.get() + change));

        let first = new();
        let second = new();
        assert_eq!(count(), 2);
        drop(first);
        assert_eq!(count(), 1);
        drop(second);
        catch_unwind(|| {
            let _counted = Counted::new(|change| COUNT.set(COUNT.get() + change));
            panic!("expected in this test");
        })
        .unwrap_err();
        assert_eq!(count(), 0);
    }

    #[test]
    fn milliseconds() {
        assert_eq!(millis(Duration::from_micros(1500)), 1.5);
    }
}
