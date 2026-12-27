//! Work that goes on if the client goes away: uploads and generations.

use std::{
    future::Future,
    sync::{Mutex, MutexGuard, PoisonError},
    time::Duration,
};

use tokio::{task::JoinSet, time::timeout};

use crate::error::{Error, Result};

/// `None` after `shutdown`.
pub struct Tasks(Mutex<Option<JoinSet<()>>>);

impl Tasks {
    pub fn new() -> Self {
        Self(Mutex::new(Some(JoinSet::new())))
    }

    /// `Busy` after `shutdown`.
    pub fn spawn(&self, task: impl Future<Output = ()> + Send + 'static) -> Result<()> {
        let mut tasks = self.lock();
        let tasks = tasks.as_mut().ok_or(Error::Busy)?;
        // Otherwise finished ones would be kept until the shutdown.
        while tasks.try_join_next().is_some() {}
        tasks.spawn(task);
        Ok(())
    }

    /// Refuses new tasks, waits for the running ones and stops the rest.
    pub async fn shutdown(&self, limit: Duration) {
        let Some(mut tasks) = self.lock().take() else {
            return;
        };

        let wait = async { while tasks.join_next().await.is_some() {} };
        if timeout(limit, wait).await.is_err() {
            while tasks.try_join_next().is_some() {}
            if !tasks.is_empty() {
                tracing::warn!(count = tasks.len(), "stopped uploads and image tasks");
            }
            tasks.shutdown().await;
        }
    }

    fn lock(&self) -> MutexGuard<'_, Option<JoinSet<()>>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}
