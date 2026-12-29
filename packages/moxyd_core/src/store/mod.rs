//! `Storage` with the errors, the log and the time limit of this crate.

#[cfg(any(test, feature = "internals"))]
mod faults;

use std::{future::Future, io, ops::RangeBounds, time::Duration};

use bytes::Bytes;
use futures::{Stream, StreamExt, TryStreamExt, stream::BoxStream};
use moxyd_storage::{FileVersion, ObjectId, ObjectKey, ReadObject, Storage, TokenName, TokenUse};
use tokio::time::timeout;

use crate::error::{BoxError, Error, Result};

#[cfg(any(test, feature = "internals"))]
pub use faults::{Action, Faults, Op};

pub struct Store {
    storage: Storage,
    /// Longest read or write of one small image file, see `in_time`.
    limit: Duration,
    #[cfg(any(test, feature = "internals"))]
    pub faults: Faults,
}

pub struct StoredFile {
    /// Full size.
    pub size: u64,
    /// What `body` contains.
    pub range: std::ops::Range<u64>,
    /// For `read_part`.
    pub version: FileVersion,
    pub body: BoxStream<'static, Result<Bytes>>,
}

impl StoredFile {
    fn new(key: &ObjectKey, file: ReadObject) -> Self {
        let key = key.clone();
        Self {
            size: file.size,
            range: file.range,
            version: file.file,
            body: file
                .body
                .map(move |bytes| bytes.map_err(|err| storage_failed(&key, err)))
                .boxed(),
        }
    }
}

impl Store {
    pub fn new(storage: Storage, limit: Duration) -> Self {
        Self {
            storage,
            limit,
            #[cfg(any(test, feature = "internals"))]
            faults: Faults::default(),
        }
    }

    pub async fn check(&self) -> Result<()> {
        self.storage.check().await.map_err(check_failed)
    }

    pub async fn prepare(&self) -> Result<()> {
        self.storage.prepare().await.map_err(check_failed)
    }

    pub async fn read(&self, key: &ObjectKey, range: impl RangeBounds<u64>) -> Result<StoredFile> {
        #[cfg(any(test, feature = "internals"))]
        self.faults
            .call(Op::Read, Some(&key.part))
            .await
            .map_err(|err| self.failed(key, err))?;

        let file = self.storage.read(key, range).await;
        #[cfg(any(test, feature = "internals"))]
        self.faults.answer().await;
        let file = file.map_err(|err| self.convert(key, err))?;
        Ok(StoredFile::new(key, file))
    }

    /// Another part of a file that `read` has opened. `None` if it is not there any
    /// more, or not the same one.
    pub async fn read_part(
        &self,
        key: &ObjectKey,
        version: &FileVersion,
        range: impl RangeBounds<u64>,
    ) -> Result<Option<StoredFile>> {
        #[cfg(any(test, feature = "internals"))]
        self.faults
            .call(Op::Read, Some(&key.part))
            .await
            .map_err(|err| self.failed(key, err))?;

        match self.storage.read_part(version, range).await {
            Ok(file) => Ok(Some(StoredFile::new(key, file))),
            Err(moxyd_storage::Error::Replaced | moxyd_storage::Error::NotFound) => Ok(None),
            Err(err) => Err(self.convert(key, err)),
        }
    }

    /// See [`Storage::objects`].
    pub fn objects(
        &self,
        bucket: &str,
        tenant: Option<&str>,
    ) -> Result<BoxStream<'static, Result<ObjectId>>> {
        let failed = |err: moxyd_storage::Error| Error::Storage(std::sync::Arc::new(err));
        let objects = self
            .storage
            .objects(bucket, tenant)
            .map_err(|err| match err {
                moxyd_storage::Error::UnknownBucket | moxyd_storage::Error::InvalidKey(_) => {
                    Error::NotFound
                }
                err => failed(err),
            })?;
        Ok(objects
            .map_err(move |err| {
                tracing::error!(error = &err as &dyn std::error::Error, "listing failed");
                failed(err)
            })
            .boxed())
    }

    /// An [`Error`] that `body` yields is returned as it is.
    pub async fn write<S>(&self, key: &ObjectKey, body: S) -> Result<()>
    where
        S: Stream<Item = Result<Bytes, BoxError>> + Send,
    {
        #[cfg(any(test, feature = "internals"))]
        self.faults
            .call(Op::Write, Some(&key.part))
            .await
            .map_err(|err| self.failed(key, err))?;

        let written = self.storage.write(key, body).await;
        written.map(drop).map_err(|err| self.convert(key, err))
    }

    /// See [`Storage::token_use`].
    pub async fn token_use(&self, bucket: &str, token: &TokenName) -> Result<TokenUse> {
        let used = self.storage.token_use(bucket, token).await;
        used.map_err(token_failed)
    }

    /// See [`Storage::use_token`].
    pub async fn use_token(&self, object: &ObjectId, token: &TokenName) -> Result<bool> {
        let used = self.storage.use_token(object, token).await;
        used.map_err(token_failed)
    }

    /// Removes what an upload left behind. A failure is only logged: without
    /// `_meta` the object does not exist, and `gc` removes the rest.
    pub async fn clean_up(&self, object: &ObjectId) {
        #[cfg(any(test, feature = "internals"))]
        if let Err(err) = self.faults.call(Op::Delete, None).await {
            tracing::warn!(%object, %err, "a failed upload was not removed");
            return;
        }

        if let Err(err) = self.storage.delete(object).await {
            let error = &err as &dyn std::error::Error;
            tracing::warn!(%object, error, "a failed upload was not removed");
        }
    }

    /// For images, which hold memory in the meantime. `size` is how much is read or
    /// written: a large file gets more time, one second for every MiB.
    pub async fn in_time<T>(
        &self,
        key: &ObjectKey,
        size: u64,
        work: impl Future<Output = Result<T>>,
    ) -> Result<T> {
        let limit = self.limit.saturating_add(Duration::from_secs(size >> 20));
        timeout(limit, work).await.unwrap_or_else(|_| {
            let err = io::Error::new(io::ErrorKind::TimedOut, "the storage took too long");
            Err(self.failed(key, err))
        })
    }

    /// `Storage`, after it was logged.
    pub fn failed(&self, key: &ObjectKey, err: impl Into<BoxError>) -> Error {
        storage_failed(key, err)
    }

    /// Converts an error of `moxyd_image`, and logs it if the client gets no
    /// details. `file` is the variant, if it is known.
    pub fn image_failed(
        &self,
        object: &ObjectId,
        file: Option<&str>,
        err: moxyd_image::Error,
    ) -> Error {
        if let moxyd_image::Error::TooLarge(reason) = &err {
            // The client does not learn why.
            tracing::debug!(%object, file, reason, "an image is too large");
        }
        let err = Error::from(err);
        if let Error::Encode(source) = &err {
            let error = &**source as &dyn std::error::Error;
            tracing::error!(%object, file, error, "encoding failed");
        }
        err
    }

    fn convert(&self, key: &ObjectKey, err: moxyd_storage::Error) -> Error {
        use moxyd_storage::Error as Storage;

        match err {
            Storage::NotFound => Error::NotFound,
            Storage::RangeNotSatisfiable { size } => Error::RangeNotSatisfiable { size },
            Storage::ReservedContent => Error::TypeNotAllowed,
            Storage::Body(source) => match source.downcast::<Error>() {
                Ok(err) => *err,
                Err(source) => Error::input(source),
            },
            err => self.failed(key, err),
        }
    }
}

fn check_failed(err: moxyd_storage::Error) -> Error {
    tracing::error!(error = &err as &dyn std::error::Error, "check failed");
    Error::Storage(std::sync::Arc::new(err))
}

fn token_failed(err: moxyd_storage::Error) -> Error {
    let error = &err as &dyn std::error::Error;
    tracing::error!(error, "the storage failed for a write token");
    Error::Storage(std::sync::Arc::new(err))
}

fn storage_failed(key: &ObjectKey, err: impl Into<BoxError>) -> Error {
    let err: BoxError = err.into();
    let error = &*err as &dyn std::error::Error;
    tracing::error!(object = %key.object, part = ?key.part, error, "the storage failed");
    Error::Storage(err.into())
}
