use std::{sync::Arc, time::Duration};

use bytes::Bytes;
use futures::{
    Stream, StreamExt,
    stream::{self, BoxStream, Fuse},
};
use sha2::{Digest, Sha256, digest::Output};
use tokio::time::timeout;

use super::Unread;
use crate::error::{BoxError, Error, Result};

/// The body of a client, with its limits. Counts and hashes on the way.
pub struct Input {
    body: Fuse<BoxStream<'static, Result<Bytes, BoxError>>>,
    idle_timeout: Duration,
    max_size: u64,
    size: u64,
    hash: Sha256,
}

impl Input {
    pub fn new(
        body: impl Stream<Item = Result<Bytes, BoxError>> + Send + 'static,
        idle_timeout: Duration,
        max_size: u64,
    ) -> Self {
        Self {
            body: body.boxed().fuse(),
            idle_timeout,
            max_size,
            size: 0,
            hash: Sha256::new(),
        }
    }

    pub fn limits(&self) -> Unread {
        Unread {
            max_size: self.max_size,
            idle_timeout: self.idle_timeout,
        }
    }

    pub async fn next(&mut self) -> Result<Option<Bytes>> {
        let next = timeout(self.idle_timeout, self.body.next()).await;
        let Some(bytes) = next.map_err(|_| Error::Timeout)? else {
            return Ok(None);
        };

        let bytes = bytes.map_err(|err| Error::Input(Arc::from(err)))?;
        self.size += bytes.len() as u64;
        if self.size > self.max_size {
            return Err(Error::TooLarge);
        }
        self.hash.update(&bytes);
        Ok(Some(bytes))
    }

    /// What is left, for the storage.
    pub fn rest(&mut self) -> impl Stream<Item = Result<Bytes, BoxError>> + Send {
        stream::try_unfold(self, |input| async move {
            Ok(input.next().await?.map(|bytes| (bytes, input)))
        })
    }

    /// Size and SHA-256 of everything that was read.
    pub fn finish(self) -> (u64, Output<Sha256>) {
        (self.size, self.hash.finalize())
    }
}
