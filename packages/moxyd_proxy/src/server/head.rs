//! Two time limits for the next request on a connection. hyper has only one: it
//! starts a timer when it begins to wait for a request, and drops it when all
//! headers are there.

use std::{
    future::Future,
    pin::Pin,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering::Relaxed},
    },
    task::{Context, Poll},
    time::{Duration, Instant},
};

use hyper::rt::{Sleep, Timer};

/// For all headers of a request, after their first byte.
const HEADER_TIMEOUT: Duration = Duration::from_secs(10);
/// For a connection without a request. Longer than the 60 seconds of nginx and
/// most load balancers: whoever closes first must not be moxyd, otherwise they
/// could just be sending an upload into the connection, and never repeat it.
pub const IDLE_TIMEOUT: Duration = Duration::from_secs(75);

/// Whether anything was received since the timer started. The socket sets it.
#[derive(Clone, Default)]
pub struct Arrived(Arc<AtomicBool>);

impl Arrived {
    pub fn set(&self) {
        self.0.store(true, Relaxed);
    }
}

/// Only for `header_read_timeout`, with [`IDLE_TIMEOUT`].
pub struct HeadTimer {
    arrived: Arrived,
}

struct HeadSleep {
    arrived: Arrived,
    /// Whether `HEADER_TIMEOUT` counts now.
    in_headers: bool,
    sleep: Pin<Box<tokio::time::Sleep>>,
}

impl HeadTimer {
    pub fn new(arrived: Arrived) -> Self {
        Self { arrived }
    }
}

impl Timer for HeadTimer {
    fn sleep(&self, duration: Duration) -> Pin<Box<dyn Sleep>> {
        self.sleep_until(self.now() + duration)
    }

    fn sleep_until(&self, deadline: Instant) -> Pin<Box<dyn Sleep>> {
        self.arrived.0.store(false, Relaxed);
        Box::pin(HeadSleep {
            arrived: self.arrived.clone(),
            in_headers: false,
            sleep: Box::pin(tokio::time::sleep_until(deadline.into())),
        })
    }

    fn now(&self) -> Instant {
        tokio::time::Instant::now().into()
    }
}

impl Sleep for HeadSleep {}

impl Future for HeadSleep {
    type Output = ();

    /// hyper polls it after everything that it received.
    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<()> {
        if !self.in_headers && self.arrived.0.load(Relaxed) {
            self.in_headers = true;
            let deadline = tokio::time::Instant::now() + HEADER_TIMEOUT;
            self.sleep.as_mut().reset(deadline);
        }
        self.sleep.as_mut().poll(cx)
    }
}

#[cfg(test)]
mod tests {
    use tokio::time::Instant;

    use super::*;

    #[tokio::test(start_paused = true)]
    async fn two_limits() {
        let arrived = Arrived::default();
        let timer = HeadTimer::new(arrived.clone());
        let elapsed = async |sleep: Pin<Box<dyn Sleep>>| {
            let begin = Instant::now();
            sleep.await;
            begin.elapsed().as_secs()
        };

        // From the last request, does not count.
        arrived.set();
        let idle = timer.sleep(IDLE_TIMEOUT);
        assert_eq!(elapsed(idle).await, 75);

        let mut head = timer.sleep(IDLE_TIMEOUT);
        let wait = tokio::time::timeout(Duration::from_secs(50), &mut head);
        assert!(wait.await.is_err());
        arrived.set();
        assert_eq!(elapsed(head).await, 10);
    }
}
