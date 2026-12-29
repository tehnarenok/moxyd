mod backend;
mod keys;
mod operation;
mod read;

use std::{
    collections::HashMap,
    ops::RangeBounds,
    pin::pin,
    sync::Arc,
    time::{Duration, Instant},
};

use bytes::{Bytes, BytesMut};
use futures::{
    Stream, StreamExt, TryStreamExt,
    future::{ready, try_join_all},
    stream::BoxStream,
};
use moxyd_types::{ObjectId, is_name};
use opendal::Writer;
use tokio::time::timeout;
use tracing::Instrument;
use uuid::Uuid;

pub use self::read::{FileVersion, ReadObject};
use self::{backend::Backend, operation::Operation};
use crate::{
    config::StorageConfig,
    constants::{CHECK_TIMEOUT, META_FILE, USED_DIR},
    crypto::{Encryptor, Keyring, MAGIC},
    error::{BoxError, Error, Result},
    path::join,
    tree::{ObjectKey, bucket_dir, object_dir, object_of_meta, uuid_dir},
};

/// Cheap to clone and safe to share between tasks.
#[derive(Clone)]
pub struct Storage {
    inner: Arc<Inner>,
}

struct Inner {
    /// Every storage of the config, by name.
    backends: HashMap<String, Backend>,
    buckets: HashMap<String, Bucket>,
    keys: Keyring,
}

/// Name of a write token that works once.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct TokenName {
    /// Unix day on which the token expires.
    pub day: u64,
    pub hash: [u8; 32],
}

/// What is known about a write token that works once.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TokenUse {
    Unused,
    /// Used, but by which object is not known yet, or never after a crash.
    Unknown,
    By(Uuid),
}

struct Bucket {
    /// Name of the storage.
    storage: String,
    backend: Backend,
    encryption: bool,
    allow_plaintext: bool,
}

impl Storage {
    pub fn new(config: StorageConfig) -> Result<Self> {
        let keys = Keyring::new(config.encryption)?;

        let backends = config
            .storages
            .iter()
            .map(|(name, storage)| Ok((name.clone(), Backend::new(name, storage)?)))
            .collect::<Result<HashMap<_, _>>>()?;

        let buckets = config
            .buckets
            .into_iter()
            .map(|(name, bucket)| {
                let fail = |reason: String| {
                    Err(Error::InvalidConfig(format!("bucket {name:?}: {reason}")))
                };

                if !is_name(&name) {
                    return fail("invalid name".into());
                }
                let Some(backend) = backends.get(&bucket.storage) else {
                    return fail(format!("unknown storage {:?}", bucket.storage));
                };
                if bucket.encryption && !keys.has_active() {
                    return fail("encryption is on, but there is no active key".into());
                }

                let bucket = Bucket {
                    backend: backend.clone(),
                    storage: bucket.storage,
                    encryption: bucket.encryption,
                    allow_plaintext: bucket.allow_plaintext,
                };
                Ok((name, bucket))
            })
            .collect::<Result<_>>()?;

        Ok(Self {
            inner: Arc::new(Inner {
                backends,
                buckets,
                keys,
            }),
        })
    }

    /// Fails if a storage cannot be reached, for example because the S3 bucket
    /// does not exist: `read` would only say `NotFound`. Also fails if an
    /// encryption key is not the one that was used there. Writes nothing and
    /// takes at most 15 seconds.
    pub async fn check(&self) -> Result<()> {
        self.check_all(false).await
    }

    /// [`check`](Self::check) for the start of a server: also remembers the
    /// encryption keys that a storage does not know yet.
    pub async fn prepare(&self) -> Result<()> {
        self.check_all(true).await
    }

    async fn check_all(&self, create: bool) -> Result<()> {
        let inner = &self.inner;
        let checks = inner.backends.iter().map(|(name, backend)| async move {
            let unavailable = |source| Error::Unavailable {
                storage: name.clone(),
                source,
            };
            let check = async {
                backend.check().await.map_err(unavailable)?;
                match inner.encrypts(name) {
                    true => keys::check(name, backend, &inner.keys, create).await,
                    false => Ok(()),
                }
            };
            let operation = Operation::start("check", name, None, None);
            let result = timeout(CHECK_TIMEOUT, check)
                .instrument(operation.span())
                .await
                .unwrap_or_else(|err| Err(unavailable(err.into())));
            operation.finish(&result);
            result
        });

        try_join_all(checks).await?;
        Ok(())
    }

    /// Whether an upload to `bucket` has used this token.
    pub async fn token_use(&self, bucket: &str, token: &TokenName) -> Result<TokenUse> {
        let Bucket {
            backend, storage, ..
        } = self.bucket(bucket)?;
        let operation = Operation::start("read_token", storage, None, None);
        let file = backend
            .read_small(&token.path(&backend.prefix))
            .instrument(operation.span())
            .await;
        operation.finish(&file);
        Ok(match file? {
            None => TokenUse::Unused,
            Some(content) => std::str::from_utf8(&content)
                .ok()
                .and_then(|id| Uuid::parse_str(id).ok())
                .map_or(TokenUse::Unknown, TokenUse::By),
        })
    }

    /// Marks a token as used by `object`. Returns `false` if it was used before,
    /// see [`token_use`](Self::token_use): of several calls at once, also from
    /// other processes, at most one gets `true`.
    ///
    /// After a lost answer of S3, `false` can also mean this very call.
    pub async fn use_token(&self, object: &ObjectId, token: &TokenName) -> Result<bool> {
        let Bucket {
            backend, storage, ..
        } = self.bucket(&object.bucket)?;
        let content = object.id.to_string().into();
        let operation = Operation::start("use_token", storage, Some(object), None);
        let result = backend
            .create_new(&token.path(&backend.prefix), content)
            .instrument(operation.span())
            .await;
        operation.finish(&result);
        result
    }

    /// Streams `body` into a file and returns the plaintext size.
    ///
    /// The file becomes visible only when complete. If `body` yields an error,
    /// the write is aborted. An existing file is replaced.
    pub async fn write<S>(&self, key: &ObjectKey, body: S) -> Result<u64>
    where
        S: Stream<Item = Result<Bytes, BoxError>> + Send,
    {
        key.validate()?;
        let bucket = self.bucket(&key.object.bucket)?;
        let operation =
            Operation::start("write", &bucket.storage, Some(&key.object), Some(&key.part));
        let mut busy = Duration::ZERO;
        let result = self
            .write_file(bucket, key, body, &mut busy)
            .instrument(operation.span())
            .await;
        operation.finish_after(&result, busy);
        result
    }

    /// Adds the time that was spent in the storage to `busy`.
    async fn write_file<S>(
        &self,
        bucket: &Bucket,
        key: &ObjectKey,
        body: S,
        busy: &mut Duration,
    ) -> Result<u64>
    where
        S: Stream<Item = Result<Bytes, BoxError>> + Send,
    {
        let encryptor = bucket
            .encryption
            .then(|| {
                self.inner
                    .keys
                    .encryptor(key.object.id, key.part.file_name())
            })
            .transpose()?;

        let path = key.path(&bucket.backend.prefix);
        let mut sink = Sink::open(&bucket.backend, &path, busy).await?;
        let written = match encryptor {
            Some(encryptor) => write_encrypted(&mut sink, encryptor, body).await,
            None => write_plain(&mut sink, body).await,
        };
        let result = match written {
            Ok(size) => sink.close().await.map(|()| size),
            Err(err) => Err(err),
        };

        if result.is_err() {
            // The first error matters more. What a failed abort leaves behind
            // is never visible as an object.
            let _ = sink.writer.abort().await;
        }
        result
    }

    /// Reads a plaintext range, clamped to the size. `..` reads everything.
    ///
    /// The first chunk is verified before this returns. Damage found later is
    /// an error inside `ReadObject::body`.
    pub async fn read(&self, key: &ObjectKey, range: impl RangeBounds<u64>) -> Result<ReadObject> {
        key.validate()?;
        let bucket = self.bucket(&key.object.bucket)?;

        let operation =
            Operation::start("read", &bucket.storage, Some(&key.object), Some(&key.part));
        let result = read::read(bucket, &self.inner.keys, key, read::Requested::new(range))
            .instrument(operation.span())
            .await;
        operation.finish(&result);
        result
    }

    /// Reads more of a file that [`read`](Self::read) has opened, with one
    /// request, and never of another version: that is [`Error::Replaced`].
    pub async fn read_part(
        &self,
        file: &FileVersion,
        range: impl RangeBounds<u64>,
    ) -> Result<ReadObject> {
        let ObjectKey { object, part } = file.key();
        let bucket = self.bucket(&object.bucket)?;

        let operation = Operation::start("read", &bucket.storage, Some(object), Some(part));
        let requested = read::Requested::new(range);
        let result = read::read_part(bucket, &self.inner.keys, file, requested)
            .instrument(operation.span())
            .await;
        operation.finish(&result);
        result
    }

    /// Deletes the whole upload with all its parts. `_meta` goes last, so an
    /// interrupted deletion can be repeated. A missing object is not an error.
    pub async fn delete(&self, object: &ObjectId) -> Result<()> {
        object.validate().map_err(Error::invalid_object)?;
        let Bucket {
            backend, storage, ..
        } = self.bucket(&object.bucket)?;
        let operation = Operation::start("delete", storage, Some(object), None);
        let result = delete_files(backend, object)
            .instrument(operation.span())
            .await;
        operation.finish(&result);
        result
    }

    /// Every object of a bucket, or of one tenant in it. Not only of tenants that
    /// are in the config: the caller may know them from an earlier one.
    ///
    /// An object is what has a `_meta`. Files at other paths than those of this
    /// crate are skipped. The stream can go on after an error: on the filesystem,
    /// only the objects in one folder are missing then. Call [`check`](Self::check)
    /// before: a missing S3 bucket can look like an empty one.
    pub fn objects(
        &self,
        bucket: &str,
        tenant: Option<&str>,
    ) -> Result<BoxStream<'static, Result<ObjectId>>> {
        if tenant.is_some_and(|tenant| !is_name(tenant)) {
            return Err(Error::InvalidKey("tenant name"));
        }
        let backend = &self.bucket(bucket)?.backend;
        let prefix = backend.prefix.clone();
        let bucket = bucket.to_owned();
        Ok(backend
            .walk(bucket_dir(&bucket, tenant, &prefix))
            .try_filter_map(move |path| ready(Ok(object_of_meta(&path, &bucket, &prefix))))
            .boxed())
    }

    fn bucket(&self, name: &str) -> Result<&Bucket> {
        self.inner.buckets.get(name).ok_or(Error::UnknownBucket)
    }
}

impl Inner {
    /// Whether an encrypted bucket is in this storage.
    fn encrypts(&self, storage: &str) -> bool {
        self.buckets
            .values()
            .any(|bucket| bucket.encryption && bucket.storage == storage)
    }
}

impl TokenName {
    fn path(&self, prefix: &str) -> String {
        let name: String = self.hash.iter().map(|byte| format!("{byte:02x}")).collect();
        join([prefix, USED_DIR, &self.day.to_string(), &name])
    }
}

impl std::fmt::Debug for Storage {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Storage")
            .field("buckets", &self.inner.buckets.keys())
            .finish_non_exhaustive()
    }
}

/// See [`Storage::delete`].
async fn delete_files(backend: &Backend, object: &ObjectId) -> Result<()> {
    let dir = object_dir(object, &backend.prefix);
    let meta = join([dir.as_str(), META_FILE]);

    let mut files = backend.list_files(&dir).await?;
    files.retain(|path| *path != meta);
    backend.delete_files(files).await?;
    backend.delete_files(vec![meta]).await?;

    backend.remove_empty_dir(&dir).await?;
    backend
        .remove_empty_dir(&uuid_dir(object, &backend.prefix))
        .await
}

/// Writes a file, and measures how long the storage takes. The rest of the time
/// belongs to whoever sends the body.
struct Sink<'a> {
    writer: Writer,
    busy: &'a mut Duration,
}

impl<'a> Sink<'a> {
    async fn open(backend: &Backend, path: &str, busy: &'a mut Duration) -> Result<Self> {
        let begin = Instant::now();
        let writer = backend.writer(path).await;
        *busy += begin.elapsed();
        Ok(Self {
            writer: writer?,
            busy,
        })
    }

    async fn write(&mut self, bytes: Bytes) -> Result<()> {
        let begin = Instant::now();
        let written = self.writer.write(bytes).await;
        *self.busy += begin.elapsed();
        written.map_err(|err| Error::Backend(err.into()))
    }

    async fn close(&mut self) -> Result<()> {
        let begin = Instant::now();
        let closed = self.writer.close().await;
        *self.busy += begin.elapsed();
        closed.map(drop).map_err(|err| Error::Backend(err.into()))
    }
}

async fn write_encrypted(
    sink: &mut Sink<'_>,
    mut encryptor: Encryptor,
    body: impl Stream<Item = Result<Bytes, BoxError>> + Send,
) -> Result<u64> {
    let mut body = pin!(body);
    let mut size = 0;

    sink.write(encryptor.header()).await?;
    while let Some(data) = body.next().await {
        let mut data = data.map_err(Error::Body)?;
        size += data.len() as u64;
        while let Some(chunk) = encryptor.push(&mut data) {
            sink.write(chunk).await?;
        }
    }
    sink.write(encryptor.finish()).await?;

    Ok(size)
}

async fn write_plain(
    sink: &mut Sink<'_>,
    body: impl Stream<Item = Result<Bytes, BoxError>> + Send,
) -> Result<u64> {
    let mut body = pin!(body);
    let mut size = 0;
    // Held back until there is enough to compare with the magic.
    let mut head = Some(BytesMut::new());

    while let Some(data) = body.next().await {
        let mut data = data.map_err(Error::Body)?;
        size += data.len() as u64;

        if let Some(mut start) = head.take() {
            start.extend_from_slice(&data.split_to(data.len().min(MAGIC.len() - start.len())));
            if start.len() < MAGIC.len() {
                head = Some(start);
                continue;
            }
            if start == MAGIC[..] {
                return Err(Error::ReservedContent);
            }
            sink.write(start.freeze()).await?;
        }
        sink.write(data).await?;
    }
    if let Some(start) = head {
        sink.write(start.freeze()).await?;
    }

    Ok(size)
}
