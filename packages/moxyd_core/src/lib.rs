//! Everything that is moxyd but not HTTP: who may do what, how an upload is
//! stored, and how a variant is found or made.
//!
//! The entry point is [`Core`]. Every function that a client can reach takes
//! [`Credentials`], so nobody can forget to check them. Only `objects` and
//! `original` do not, they are for `moxyd_cli`. See `SPEC.md`.

mod access;
mod clock;
mod config;
mod error;
mod generate;
mod memory;
mod meta;
mod original;
mod read;
mod store;
mod tasks;
mod types;
mod upload;

use std::{collections::HashSet, fmt, sync::Arc, time::Duration};

use bytes::Bytes;
use futures::{Stream, stream::BoxStream};
use moxyd_image::{ImageProcessor, SourceFormat};
use moxyd_storage::Storage;
use moxyd_types::{metric, metrics::Counted};
use tokio::sync::{Semaphore, oneshot};
use tracing::{Instrument, field::Empty, info_span};

pub use access::{Credentials, GrantedBy};
pub use config::{
    Access, Bucket, CoreConfig, CoreLimits, Files, Images, Mode, Parameter, SourceLimit, Tenant,
    Unknown, Variant, Visibility,
};
pub use error::{BoxError, Error, Result};
pub use moxyd_auth::{ObjectPath, UploadPath, UrlName};
pub use moxyd_image::OutputFormat;
pub use moxyd_storage::{MediaType, ObjectId};
pub use original::Original;
pub use read::{Found, Read};
pub use upload::{MediaInfo, TilesInfo, Unread, Uploaded, UploadedVariant};

use access::Rules;
use clock::Clock;
use generate::{Line, Running};
use memory::Memory;
use store::Store;
use tasks::Tasks;
use upload::{Claims, Input};

/// Cheap to clone. Create it once per process, otherwise the memory limits do
/// not hold.
#[derive(Clone)]
pub struct Core {
    inner: Arc<Inner>,
}

struct Inner {
    rules: Rules,
    store: Store,
    processor: ImageProcessor,
    /// Images that are being uploaded.
    upload_memory: Memory,
    /// Originals that are read for variants.
    source_memory: Memory,
    /// One permit per upload of a file.
    file_uploads: Semaphore,
    /// Write tokens that are being used.
    claims: Claims,
    limits: CoreLimits,
    running: Running,
    line: Line,
    tasks: Tasks,
    clock: Clock,
}

impl Core {
    pub fn new(config: CoreConfig) -> Result<Self> {
        let CoreConfig {
            storage,
            image_limits,
            issuers,
            limits,
            buckets,
        } = config;

        let names: HashSet<_> = buckets.keys().collect();
        if names != storage.buckets.keys().collect() {
            let reason = "`storage` has other buckets than `buckets`";
            return Err(Error::InvalidConfig(reason.into()));
        }
        let upload_memory = Memory::new("limits.upload_memory", limits.upload_memory)?;
        let source_memory = Memory::new("limits.source_memory", limits.source_memory)?;
        for (name, bucket) in &buckets {
            let Some(images) = &bucket.images else {
                continue;
            };
            // A TIFF is not collected in memory when it is uploaded.
            let collected = images.max_size.iter();
            let collected = collected.filter(|(format, _)| *format != SourceFormat::Tiff);
            let collected = collected.map(|(_, size)| size).max().unwrap_or(0);
            for (memory, size) in [
                (&upload_memory, collected),
                (&source_memory, images.max_size.largest()),
            ] {
                if !memory.can_hold(size) {
                    return Err(Error::InvalidConfig(format!(
                        "bucket {name:?}: `images.max_size` must not be above `{}`",
                        memory.name
                    )));
                }
            }
        }
        for (setting, count) in [
            ("file_uploads", limits.file_uploads),
            ("max_waiting_variants", limits.max_waiting_variants),
        ] {
            if !(1..=Semaphore::MAX_PERMITS).contains(&count) {
                let reason = format!("`{setting}` must not be {count}");
                return Err(Error::InvalidConfig(reason));
            }
        }
        // One more than images are processed at once: the next original is then
        // already read when a thread becomes free.
        let line = Line::new(
            image_limits.max_jobs.saturating_add(1),
            limits.max_waiting_variants,
        );

        let rules = Rules::new(issuers, buckets)?;
        let storage = Storage::new(storage).map_err(|err| {
            Error::InvalidConfig(match err {
                moxyd_storage::Error::InvalidConfig(reason) => reason,
                err => err.to_string(),
            })
        })?;

        Ok(Self {
            inner: Arc::new(Inner {
                rules,
                store: Store::new(storage, limits.image_storage_timeout),
                processor: ImageProcessor::new(image_limits)?,
                upload_memory,
                source_memory,
                file_uploads: Semaphore::new(limits.file_uploads),
                claims: Claims::default(),
                limits,
                running: Running::default(),
                line,
                tasks: Tasks::new(),
                clock: Clock::default(),
            }),
        })
    }

    /// Are all storages reachable, and are the encryption keys the right ones?
    /// Writes nothing and takes at most 15 seconds.
    pub async fn check(&self) -> Result<()> {
        self.inner.store.check().await
    }

    /// [`check`](Self::check) for the start of a server: also remembers new
    /// encryption keys in the storages, so that a wrong one is noticed later.
    pub async fn prepare(&self) -> Result<()> {
        self.inner.store.prepare().await
    }

    /// `size` is the announced one, for an early refusal.
    ///
    /// Runs as a task that reads `body`. If the client goes away before the last
    /// byte, `body` must fail, and nothing is stored. If it goes away later, the
    /// upload is finished.
    ///
    /// With a token that works once and was used before, returns the answer of
    /// that upload without reading `body`. See [`Uploaded::repeated`].
    pub async fn upload<S>(
        &self,
        area: &UploadPath,
        credentials: &Credentials<'_>,
        size: Option<u64>,
        body: S,
    ) -> Result<Uploaded>
    where
        S: Stream<Item = Result<Bytes, BoxError>> + Send + 'static,
    {
        let inner = &self.inner;
        let allowed = inner.rules.upload(area, credentials, inner.clock.now())?;
        if size.is_some_and(|size| size > allowed.max_size) {
            return Err(Error::TooLarge);
        }

        let input = Input::new(body, inner.limits.upload_idle_timeout, allowed.max_size);
        let (sender, result) = oneshot::channel();
        let (task, area) = (inner.clone(), area.clone());
        let span = info_span!(
            "upload",
            bucket = area.bucket,
            media = area.media.name(),
            object = Empty,
            result = Empty,
            otel.status_code = Empty,
        );
        let work = async move {
            let _active = Counted::new(|change| metric!(counter.moxyd.upload.active = change));
            let result = task
                .upload(area, allowed.rules, allowed.once, size, input)
                .await;
            // Nobody is there if the client went away.
            let _ = sender.send(result);
        };
        inner.tasks.spawn(work.instrument(span))?;
        // Only fails if `shutdown` stopped the task.
        result.await.unwrap_or(Err(Error::Busy))
    }

    /// No I/O. Everything that can be decided without the storage.
    ///
    /// `accepted` are the formats that the client names explicitly. Their order
    /// does not matter.
    pub fn open(
        &self,
        path: &ObjectPath,
        credentials: &Credentials<'_>,
        accepted: &[OutputFormat],
    ) -> Result<Found> {
        let inner = &self.inner;
        let opened = inner
            .rules
            .open(path, credentials, accepted, inner.clock.now())?;
        Ok(Found::new(
            inner.clone(),
            path.object.clone(),
            opened.grant,
            opened.expires_at,
            opened.content,
        ))
    }

    /// An expired object is `NotFound`, like everything that is refused without
    /// the storage.
    pub async fn exists(&self, object: &ObjectId, credentials: &Credentials<'_>) -> Result<bool> {
        let inner = &self.inner;
        inner.rules.exists(object, credentials, inner.clock.now())?;
        match inner.store.load_meta(object).await {
            Ok(_) => Ok(true),
            Err(Error::NotFound) => Ok(false),
            Err(err) => Err(err),
        }
    }

    /// **Without any check of access**, only for commands on the server itself.
    /// Every object of a bucket or of one of its tenants, also expired ones.
    /// `NotFound` if there is no such bucket. Can go on after an error, see
    /// `Storage::objects`.
    pub fn objects(
        &self,
        bucket: &str,
        tenant: Option<&str>,
    ) -> Result<BoxStream<'static, Result<ObjectId>>> {
        self.inner.store.objects(bucket, tenant)
    }

    /// **Without any check of access**, like [`objects`](Self::objects).
    pub async fn original(&self, object: &ObjectId) -> Result<Original> {
        Original::find(self.inner.clone(), object.clone()).await
    }

    /// Refuses new uploads and generations with `Busy`, also those that still
    /// wait for their turn, waits for the running ones, and stops what is left
    /// after `timeout`. Files that exist can still be read.
    pub async fn shutdown(&self, timeout: Duration) {
        // Nothing is lost: what waits there is made at the next request.
        self.inner.line.close();
        self.inner.tasks.shutdown(timeout).await;
    }
}

impl fmt::Debug for Core {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Core")
            .field("limits", &self.inner.limits)
            .finish_non_exhaustive()
    }
}

/// For tests, also those of other crates. Not part of the API.
#[cfg(any(test, feature = "internals"))]
#[doc(hidden)]
pub mod internals {
    use std::time::SystemTime;

    use crate::Core;
    pub use crate::store::{Action, Faults, Op};

    pub fn set_now(core: &Core, time: SystemTime) {
        core.inner.clock.set(time);
    }

    pub fn faults(core: &Core) -> &Faults {
        &core.inner.store.faults
    }
}

#[cfg(test)]
mod tests;
