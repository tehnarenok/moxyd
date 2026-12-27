#[cfg(any(test, feature = "internals"))]
use std::sync::{Mutex, PoisonError};
use std::time::SystemTime;

/// The current time, which tests can set.
#[derive(Default)]
pub struct Clock {
    #[cfg(any(test, feature = "internals"))]
    fixed: Mutex<Option<SystemTime>>,
}

impl Clock {
    pub fn now(&self) -> SystemTime {
        #[cfg(any(test, feature = "internals"))]
        if let Some(time) = *self.fixed.lock().unwrap_or_else(PoisonError::into_inner) {
            return time;
        }
        SystemTime::now()
    }

    #[cfg(any(test, feature = "internals"))]
    pub fn set(&self, time: SystemTime) {
        *self.fixed.lock().unwrap_or_else(PoisonError::into_inner) = Some(time);
    }
}
