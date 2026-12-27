//! The body of an upload, which `Core` gets, and gives back if it refuses.

use std::{
    pin::Pin,
    task::{Context, Poll},
    time::Duration,
};

use axum::body::{Body, BodyDataStream};
use bytes::Bytes;
use futures::{Stream, StreamExt};
use moxyd_core::Unread;
use tokio::{sync::oneshot, time::timeout};

/// How long the rest of a refused body is read.
const REFUSED_BODY_TIMEOUT: Duration = Duration::from_secs(2);

/// How much of a body that is not wanted is read.
pub enum Rest {
    /// Of a refused one: only for a moment.
    Refused,
    /// Of an upload that is answered without it: as much as of any upload.
    Repeated(Unread),
}

/// A stream that returns the body to its owner when it is dropped.
pub struct Lent {
    /// `None` only while it is dropped.
    body: Option<BodyDataStream>,
    /// Whether anything was asked for.
    was_read: bool,
    owner: Option<oneshot::Sender<Returned>>,
}

pub struct Returned {
    body: BodyDataStream,
    was_read: bool,
}

impl Lent {
    pub fn new(body: Body) -> (Self, oneshot::Receiver<Returned>) {
        let (owner, returned) = oneshot::channel();
        let lent = Self {
            body: Some(body.into_data_stream()),
            was_read: false,
            owner: Some(owner),
        };
        (lent, returned)
    }
}

impl Stream for Lent {
    type Item = Result<Bytes, axum::Error>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        self.was_read = true;
        match &mut self.body {
            Some(body) => body.poll_next_unpin(cx),
            None => Poll::Ready(None),
        }
    }
}

impl Drop for Lent {
    fn drop(&mut self) {
        if let (Some(body), Some(owner)) = (self.body.take(), self.owner.take()) {
            // Fails if the client went away.
            let _ = owner.send(Returned {
                body,
                was_read: self.was_read,
            });
        }
    }
}

/// Reads what is left of a body that is not wanted, and drops it.
///
/// Runs **after** the response, so nobody waits for it. The connection stays open
/// as long as somebody reads the body. Without it, a client that is still sending
/// would get a broken connection instead of the response.
///
/// `waits` is for a client that asked for `100-continue`. It sends nothing
/// before the body is read, so there is nothing to drop.
pub async fn drain(returned: oneshot::Receiver<Returned>, waits: bool, rest: Rest) {
    let Ok(Returned { mut body, was_read }) = returned.await else {
        return;
    };
    if waits && !was_read {
        return;
    }
    match rest {
        Rest::Refused => {
            let all = async { while let Some(Ok(_)) = body.next().await {} };
            let _ = timeout(REFUSED_BODY_TIMEOUT, all).await;
        }
        Rest::Repeated(Unread {
            max_size,
            idle_timeout,
        }) => {
            let mut size = 0;
            while size <= max_size
                && let Ok(Some(Ok(part))) = timeout(idle_timeout, body.next()).await
            {
                size += part.len() as u64;
            }
        }
    }
}
