//! From a stream of the caller to the body of a request.
//!
//! The stream can borrow from the caller, but a body of `reqwest` cannot. So the
//! caller polls the stream, and passes the parts through a channel.

use std::{pin::pin, sync::Mutex, time::Duration};

use bytes::Bytes;
use futures_util::{Stream, StreamExt, stream};
use tokio::{
    sync::mpsc,
    time::{Instant, sleep_until},
};

use crate::error::{BoxError, Error, Result};

/// Larger parts are cut, so that progress is seen, and little waits in buffers.
const MAX_PART: usize = 64 * 1024;

pub const WRONG_SIZE: Error =
    Error::InvalidArgument("the body of the upload does not have the given `size`");

pub enum Message {
    Part(Bytes),
    /// The body is complete. Without it, the request is aborted, so half a file is
    /// never stored as a whole one.
    End,
}

pub fn channel() -> (
    mpsc::Sender<Message>,
    impl Stream<Item = Result<Bytes, BoxError>> + Send + 'static,
) {
    let (sender, receiver) = mpsc::channel(1);
    let body = stream::unfold(Some(receiver), |receiver| async {
        let mut receiver: mpsc::Receiver<Message> = receiver?;
        match receiver.recv().await {
            Some(Message::Part(part)) => Some((Ok(part), Some(receiver))),
            Some(Message::End) => None,
            None => Some((Err("the upload was aborted".into()), None)),
        }
    });
    (sender, body)
}

/// Ends without an error if nobody wants the rest.
///
/// The last part waits until the stream has ended. Otherwise moxyd would have
/// everything that `size` says, and an error after it would come too late.
pub async fn pump(
    body: impl Stream<Item = Result<Bytes, BoxError>>,
    size: Option<u64>,
    sender: mpsc::Sender<Message>,
    progress: &Progress,
) -> Result<()> {
    let mut body = pin!(body);
    let mut sent = 0;
    let mut last = None;
    while let Some(part) = body.next().await {
        let mut part = part.map_err(Error::Body)?;
        progress.made();
        sent += part.len() as u64;
        if size.is_some_and(|size| sent > size) {
            return Err(WRONG_SIZE);
        }
        while !part.is_empty() {
            let next = part.split_to(part.len().min(MAX_PART));
            if let Some(part) = last.replace(next) {
                if sender.send(Message::Part(part)).await.is_err() {
                    return Ok(());
                }
                progress.made();
            }
        }
    }
    if size.is_some_and(|size| sent != size) {
        return Err(WRONG_SIZE);
    }
    for message in last.map(Message::Part).into_iter().chain([Message::End]) {
        if sender.send(message).await.is_err() {
            return Ok(());
        }
        progress.made();
    }
    Ok(())
}

/// When something has happened for the last time.
pub struct Progress(Mutex<Instant>);

impl Progress {
    pub fn new() -> Self {
        Self(Mutex::new(Instant::now()))
    }

    fn made(&self) {
        *self.lock() = Instant::now();
    }

    /// Returns when nothing has happened for this long.
    pub async fn stopped(&self, limit: Duration) {
        loop {
            let end = *self.lock() + limit;
            if end <= Instant::now() {
                return;
            }
            sleep_until(end).await;
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Instant> {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(start_paused = true)]
    async fn progress() {
        let progress = Progress::new();
        let limit = Duration::from_secs(120);
        let begin = Instant::now();
        let work = async {
            for _ in 0..3 {
                tokio::time::sleep(Duration::from_secs(100)).await;
                progress.made();
            }
        };
        tokio::join!(progress.stopped(limit), work);
        assert_eq!(begin.elapsed(), Duration::from_secs(420));
    }
}
