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
use moxyd_image::ImageProcessor;
use moxyd_storage::Storage;
use tokio::sync::oneshot;

pub use access::{Credentials, GrantedBy};
pub use config::{
    Access, Bucket, CoreConfig, CoreLimits, Files, Images, Mode, Parameter, Tenant, Unknown,
    Variant, Visibility,
};
pub use error::{BoxError, Error, Result};
pub use moxyd_auth::{ObjectPath, UploadPath, UrlName};
pub use moxyd_image::OutputFormat;
pub use moxyd_storage::{MediaType, ObjectId};
pub use original::Original;
pub use read::{Found, Read};
pub use upload::{MediaInfo, Uploaded, UploadedVariant};

use access::Rules;
use clock::Clock;
use generate::Running;
use memory::Memory;
use store::Store;
use tasks::Tasks;
use upload::Input;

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
    memory: Memory,
    limits: CoreLimits,
    running: Running,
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
        let memory = Memory::new(limits.source_memory)?;
        for (name, bucket) in &buckets {
            if let Some(images) = &bucket.images
                && !memory.can_hold(images.max_size)
            {
                return Err(Error::InvalidConfig(format!(
                    "bucket {name:?}: `images.max_size` must not be above `source_memory`"
                )));
            }
        }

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
                memory,
                limits,
                running: Running::default(),
                tasks: Tasks::new(),
                clock: Clock::default(),
            }),
        })
    }

    /// For startup: are all storages reachable? Takes at most 15 seconds.
    pub async fn check(&self) -> Result<()> {
        self.inner.store.check().await
    }

    /// `size` is the announced one, for an early refusal.
    ///
    /// Runs as a task that reads `body`. If the client goes away before the last
    /// byte, `body` must fail, and nothing is stored. If it goes away later, the
    /// upload is finished.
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
        inner.tasks.spawn(async move {
            let result = task.upload(area, allowed.rules, size, input).await;
            // Nobody is there if the client went away.
            let _ = sender.send(result);
        })?;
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

    /// Refuses new uploads and generations with `Busy`, waits for the running
    /// ones, and stops what is left after `timeout`. Files that exist can still
    /// be read.
    pub async fn shutdown(&self, timeout: Duration) {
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
