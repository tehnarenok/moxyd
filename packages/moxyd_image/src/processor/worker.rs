//! The threads that do all image work.

use std::{
    io,
    panic::{AssertUnwindSafe, catch_unwind},
    sync::{Arc, Mutex, PoisonError, mpsc},
    thread,
};

use tracing::{error, warn};

type Task = Box<dyn FnOnce() + Send>;

/// Dropping it lets the running tasks finish and stops the threads.
pub struct Workers {
    tasks: mpsc::Sender<Task>,
}

impl Workers {
    pub fn start(count: usize) -> io::Result<Self> {
        let (tasks, queue) = mpsc::channel::<Task>();
        let queue = Arc::new(Mutex::new(queue));

        // If one cannot be started, `tasks` is dropped and the others stop.
        for index in 0..count {
            let queue = queue.clone();
            thread::Builder::new()
                .name(format!("moxyd-image-{index}"))
                .spawn(move || {
                    if let Err(err) = lower_priority() {
                        warn!("cannot lower the priority of an image thread: {err}");
                    }
                    run(&queue);
                })?;
        }
        Ok(Self { tasks })
    }

    pub fn send(&self, task: impl FnOnce() + Send + 'static) {
        // The threads live as long as `self`.
        let _ = self.tasks.send(Box::new(task));
    }
}

fn run(queue: &Mutex<mpsc::Receiver<Task>>) {
    loop {
        // The lock is released before the task starts.
        let task = queue.lock().unwrap_or_else(PoisonError::into_inner).recv();
        let Ok(task) = task else {
            return;
        };
        // Panics of codecs are caught closer to them. This keeps the thread
        // alive in any other case.
        if catch_unwind(AssertUnwindSafe(task)).is_err() {
            error!("an image task panicked");
        }
    }
}

/// The web server goes first.
#[cfg(target_os = "linux")]
fn lower_priority() -> io::Result<()> {
    const NICE: libc::c_int = 10;

    // On Linux this is a setting of the thread, and 0 is the current one.
    // SAFETY: both functions only take numbers.
    unsafe {
        // Raising the priority again is not allowed, and not wanted.
        if libc::getpriority(libc::PRIO_PROCESS, 0) < NICE
            && libc::setpriority(libc::PRIO_PROCESS, 0, NICE) != 0
        {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(())
}

#[cfg(target_os = "macos")]
fn lower_priority() -> io::Result<()> {
    // SAFETY: only takes numbers and affects the current thread.
    match unsafe { libc::pthread_set_qos_class_self_np(libc::qos_class_t::QOS_CLASS_UTILITY, 0) } {
        0 => Ok(()),
        code => Err(io::Error::from_raw_os_error(code)),
    }
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn lower_priority() -> io::Result<()> {
    Err(io::ErrorKind::Unsupported.into())
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    #[test]
    fn survives_a_panic_and_stops_when_dropped() {
        let workers = Workers::start(1).unwrap();
        let (results, received) = mpsc::channel();

        workers.send(|| panic!("expected in this test"));
        let sender = results.clone();
        workers.send(move || {
            sender
                .send(thread::current().name().map(str::to_owned))
                .unwrap();
        });
        // What was sent before is still done, then the thread ends and with it
        // the last sender.
        workers.send(move || {
            thread::sleep(Duration::from_millis(50));
            results.send(None).unwrap();
        });
        drop(workers);

        let names: Vec<_> = received.iter().collect();
        assert_eq!(names, [Some("moxyd-image-0".to_owned()), None]);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn has_a_lower_priority() {
        let nice = || unsafe { libc::getpriority(libc::PRIO_PROCESS, 0) };
        let workers = Workers::start(1).unwrap();
        let (sender, receiver) = mpsc::channel();
        let own = nice();
        workers.send(move || sender.send(nice()).unwrap());

        assert_eq!(receiver.recv().unwrap(), own.max(10));
        assert_eq!(nice(), own);
    }
}
