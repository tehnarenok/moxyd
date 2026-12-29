use std::{
    io,
    ops::Range,
    path::{Path, PathBuf},
    time::Duration,
};

use bytes::Bytes;
use futures::{Stream, StreamExt, TryStreamExt, future::ready, stream};
use moxyd_types::{metric, metrics::millis};
use opendal::{
    BufferStream, EntryMode, ErrorKind, Metadata, Operator, Writer,
    layers::{RetryEvent, RetryInterceptor, RetryLayer, TimeoutLayer},
    services::{Fs, S3},
};
use tokio::time::timeout;

use super::read::StoredBytes;
use crate::{
    config::{BackendConfig, S3Config},
    constants::{
        DEFAULT_REGION, FS_PART_SIZE, S3_ANSWER_TIMEOUT, S3_IO_TIMEOUT, S3_PART_SIZE,
        S3_STAT_TIMEOUT, TMP_DIR,
    },
    error::{BoxError, Error, Result},
    path::join_dir,
};

/// One configured storage.
#[derive(Clone)]
pub struct Backend {
    operator: Operator,
    /// S3 only: tries once, for a read that does not know the size yet. A repeated
    /// request has to be pinned to the version of the first one, and OpenDAL
    /// cannot do that.
    once: Option<Operator>,
    retries: Retries,
    /// Filesystem only: removes folders without retries. A folder that is not
    /// empty is expected there, but OpenDAL treats that error as temporary.
    dirs: Option<Operator>,
    /// For files that must not exist yet. On the filesystem without the folder
    /// for unfinished writes: the final rename would replace an existing file.
    exclusive: Operator,
    part_size: usize,
    /// Empty or ends with `/`.
    pub prefix: String,
}

impl Backend {
    pub fn new(name: &str, config: &BackendConfig) -> Result<Self> {
        let fail = |reason: &dyn std::fmt::Display| {
            Error::InvalidConfig(format!("storage {name:?}: {reason}"))
        };

        let (operators, prefix, part_size) = match config {
            BackendConfig::S3(config) => {
                let operators = s3(config).map(|operator| (operator.clone(), operator));
                (operators, &config.prefix, S3_PART_SIZE)
            }
            BackendConfig::Fs(config) => {
                let path = fs_root(&config.path).map_err(|reason| fail(&reason))?;
                (fs(path), &config.prefix, FS_PART_SIZE)
            }
        };
        let (operator, exclusive) = operators.map_err(|err| fail(&err))?;
        let retries = Retries(name.into());
        let retry = || RetryLayer::new().with_jitter().with_notify(retries.clone());

        Ok(Self {
            dirs: matches!(config, BackendConfig::Fs(_)).then(|| operator.clone()),
            once: matches!(config, BackendConfig::S3(_)).then(|| operator.clone()),
            operator: operator.layer(retry()),
            exclusive: exclusive.layer(retry()),
            retries: retries.clone(),
            part_size,
            prefix: normalize_prefix(prefix.as_deref().unwrap_or_default())
                .ok_or_else(|| fail(&"invalid prefix"))?,
        })
    }

    /// Lists one entry under the prefix. OpenDAL's own `check` lists the root,
    /// which credentials limited to the prefix may not do.
    pub async fn check(&self) -> Result<(), BoxError> {
        let mut entries = self.operator.lister_with(&self.prefix).limit(1).await?;
        entries.try_next().await?;
        Ok(())
    }

    pub async fn writer(&self, path: &str) -> Result<Writer> {
        self.operator
            .writer_with(path)
            .chunk(self.part_size)
            .await
            .map_err(|err| Error::Backend(err.into()))
    }

    /// For the few small files outside of `moxyd_data`. `None` if it is missing.
    pub async fn read_small(&self, path: &str) -> Result<Option<Bytes>> {
        match self.operator.read(path).await.map_err(Error::backend) {
            Ok(content) => Ok(Some(content.to_bytes())),
            Err(Error::NotFound) => Ok(None),
            Err(err) => Err(err),
        }
    }

    /// Returns `false` if the file is there already: of several calls at once,
    /// also from other processes, at most one gets `true`.
    ///
    /// On the filesystem, the file is empty for a moment, and stays so after a
    /// crash. After a lost answer of S3, `false` can also mean the own file.
    pub async fn create_new(&self, path: &str, content: Bytes) -> Result<bool> {
        let written = self
            .exclusive
            .write_with(path, content)
            .if_not_exists(true)
            .await;
        match written {
            Ok(_) => Ok(true),
            Err(err)
                if matches!(
                    err.kind(),
                    ErrorKind::ConditionNotMatch | ErrorKind::AlreadyExists
                ) =>
            {
                Ok(false)
            }
            Err(err) => Err(Error::Backend(err.into())),
        }
    }

    pub async fn replace(&self, path: &str, content: Bytes) -> Result<()> {
        let written = self.operator.write(path, content).await;
        written.map(drop).map_err(|err| Error::Backend(err.into()))
    }

    pub async fn stat(&self, path: &str) -> Result<Metadata> {
        self.operator.stat(path).await.map_err(Error::backend)
    }

    /// Opens the first `len` bytes or the whole file with one request, which also
    /// tells its size and version. A shorter file is not an error. `None` if the
    /// caller has to `stat` first: always on the filesystem, where that costs
    /// nothing, and on S3 if this request fails.
    pub async fn open_start(
        &self,
        path: &str,
        len: Option<u64>,
    ) -> Result<Option<(Metadata, StoredBytes)>> {
        let Some(once) = &self.once else {
            return Ok(None);
        };
        let open = async {
            let reader = once.reader(path).await?;
            let mut stream = match len {
                Some(len) => reader.into_stream(..len).await?,
                None => reader.into_stream(..).await?,
            };
            let meta = stream.metadata().await?;
            Ok::<_, opendal::Error>((meta, stream))
        };
        let err = match timeout(S3_ANSWER_TIMEOUT, open).await {
            Ok(Ok((meta, stream))) => {
                let size = meta.content_length();
                let end = len.map_or(size, |len| len.min(size));
                let bytes = self.unbroken(path, meta.clone(), end, stored_bytes(stream));
                return Ok(Some((meta, bytes)));
            }
            // S3 has no start of an empty file.
            Ok(Err(err)) if err.kind() == ErrorKind::RangeNotSatisfied => return Ok(None),
            Ok(Err(err)) => Error::backend(err),
            Err(err) => Error::Backend(err.into()),
        };
        if matches!(err, Error::NotFound) {
            return Err(err);
        }
        self.retries.report(READ, 1, Duration::ZERO, &err);
        Ok(None)
    }

    /// The first `end` bytes. If the connection breaks, reads the rest with another
    /// request, but only of the same version.
    fn unbroken(&self, path: &str, meta: Metadata, end: u64, bytes: StoredBytes) -> StoredBytes {
        // Taken when it is used, because `open` repeats its requests itself.
        let rest = Some((self.clone(), path.to_owned(), meta));
        let read = move |(mut bytes, done, mut rest): (StoredBytes, u64, Option<_>)| async move {
            loop {
                // For OpenDAL it is an error if a file ends before the range does.
                if done == end {
                    return Ok(None);
                }
                let err = match bytes.try_next().await {
                    Ok(Some(part)) => {
                        let done = done + part.len() as u64;
                        return Ok(Some((part, (bytes, done, rest))));
                    }
                    Ok(None) => return Ok(None),
                    Err(err) if err.is_temporary() => err,
                    Err(err) => return Err(err),
                };
                let Some((backend, path, meta)): Option<(Self, String, Metadata)> = rest.take()
                else {
                    return Err(err);
                };
                backend.retries.report(READ, 1, Duration::ZERO, &err);
                bytes = backend.open(&path, &meta, done..end).await?;
            }
        };
        stream::try_unfold((bytes, 0, rest), read).boxed()
    }

    /// Whether `open` never returns bytes of another version.
    pub fn pins(&self, meta: &Metadata) -> bool {
        self.operator.info().capability().read_with_if_match && meta.etag().is_some()
    }

    /// Opens stored bytes, pinned to the version in `meta` where possible.
    pub async fn open(
        &self,
        path: &str,
        meta: &Metadata,
        range: Range<u64>,
    ) -> Result<StoredBytes> {
        if range.is_empty() {
            return Ok(stream::empty().boxed());
        }

        let mut reader = self.operator.reader_with(path);
        if self.pins(meta)
            && let Some(etag) = meta.etag()
        {
            reader = reader.if_match(etag);
        }

        let stream = reader
            .await
            .map_err(Error::backend)?
            .into_stream(range)
            .await
            .map_err(Error::backend)?;
        Ok(stored_bytes(stream))
    }

    /// Paths of all files below `dir`, one page or folder at a time. A missing
    /// folder is an empty one.
    ///
    /// On the filesystem, a folder that cannot be read is an error in between,
    /// and the others follow. On S3 there are no folders, so an error is the end.
    pub fn walk(&self, dir: String) -> impl Stream<Item = Result<String>> + Send + use<> {
        let operator = self.operator.clone();
        // The recursive list of OpenDAL ends at the first error.
        let recursive = self.dirs.is_none();
        let start = (vec![dir], None);
        stream::unfold(start, move |(mut dirs, mut current)| {
            let operator = operator.clone();
            async move {
                loop {
                    let Some((dir, entries)) = &mut current else {
                        let dir: String = dirs.pop()?;
                        match operator.lister_with(&dir).recursive(recursive).await {
                            Ok(entries) => current = Some((dir, entries)),
                            Err(err) => return Some((Err(err), (dirs, None))),
                        }
                        continue;
                    };
                    match entries.next().await {
                        Some(Ok(entry)) if entry.metadata().mode() == EntryMode::DIR => {
                            // The folder itself is listed too.
                            if !recursive && entry.path() != dir {
                                dirs.push(entry.path().to_owned());
                            }
                        }
                        Some(Ok(entry)) => {
                            return Some((Ok(entry.path().to_owned()), (dirs, current)));
                        }
                        Some(Err(err)) => return Some((Err(err), (dirs, None))),
                        None => current = None,
                    }
                }
            }
        })
        .map_err(Error::backend)
        // Only a folder that is not there. `Storage::check` finds a missing S3
        // bucket.
        .filter(|path| ready(!matches!(path, Err(Error::NotFound))))
    }

    /// Files directly inside `dir`. A missing folder is an empty one.
    pub async fn list_files(&self, dir: &str) -> Result<Vec<String>> {
        let entries = match self.operator.list(dir).await.map_err(Error::backend) {
            Err(Error::NotFound) => Vec::new(),
            entries => entries?,
        };

        Ok(entries
            .into_iter()
            .filter(|entry| entry.metadata().mode() != EntryMode::DIR)
            .map(|entry| entry.path().to_owned())
            .collect())
    }

    /// Missing files are skipped.
    pub async fn delete_files(&self, paths: Vec<String>) -> Result<()> {
        if paths.is_empty() {
            return Ok(());
        }

        self.operator
            .delete_iter(paths)
            .await
            .map_err(|err| Error::Backend(err.into()))
    }

    /// Does nothing on S3, or if the folder is missing or not empty.
    pub async fn remove_empty_dir(&self, dir: &str) -> Result<()> {
        let Some(dirs) = &self.dirs else {
            return Ok(());
        };

        match dirs.delete(dir).await {
            Err(err) if !is_not_empty(&err) => match Error::backend(err) {
                Error::NotFound => Ok(()),
                err => Err(err),
            },
            _ => Ok(()),
        }
    }
}

fn s3(config: &S3Config) -> opendal::Result<Operator> {
    // Only the config decides where data goes, never the environment.
    let mut builder = S3::default()
        .disable_config_load()
        .disable_ec2_metadata()
        .bucket(&config.bucket)
        .region(config.region.as_deref().unwrap_or(DEFAULT_REGION))
        .access_key_id(&config.access_key)
        .secret_access_key(&config.secret_key);
    if let Some(endpoint) = &config.endpoint {
        builder = builder.endpoint(endpoint);
    }

    // Has to go below the retry layer: each attempt is limited on its own.
    let timeout = TimeoutLayer::new()
        .with_timeout(S3_STAT_TIMEOUT)
        .with_io_timeout(S3_IO_TIMEOUT);
    Ok(Operator::new(builder)?.layer(timeout))
}

/// OpenDAL would create a missing folder. That hides a typo or a disk that is
/// not mounted.
fn fs_root(path: &Path) -> Result<&str, String> {
    let root = path
        .to_str()
        .ok_or_else(|| format!("path {path:?} is not valid UTF-8"))?;
    if !path.is_dir() {
        return Err(format!(
            "folder {root:?} does not exist or is not accessible, create it before the first start"
        ));
    }

    Ok(root)
}

/// The usual operator, and the one for files that must not exist yet.
fn fs(root: &str) -> opendal::Result<(Operator, Operator)> {
    // A system path, not a storage one: it is absolute and has its own rules.
    let tmp: PathBuf = Path::new(root).join(TMP_DIR).components().collect();
    let atomic = Fs::default()
        .root(root)
        .atomic_write_dir(&tmp.to_string_lossy());
    Ok((
        Operator::new(atomic)?,
        Operator::new(Fs::default().root(root))?,
    ))
}

fn stored_bytes(stream: BufferStream) -> StoredBytes {
    stream
        .map_ok(|buffer| buffer.to_bytes())
        .map_err(Error::backend)
        .boxed()
}

/// The name of the operation in OpenDAL.
const READ: &str = "read";

/// Tells about every repeated request. Holds the name of the storage.
#[derive(Clone)]
struct Retries(String);

impl RetryInterceptor for Retries {
    fn intercept(&self, event: RetryEvent<'_>) {
        let operation = event.op.into_static();
        self.report(operation, event.attempt, event.retry_after, event.err);
    }
}

impl Retries {
    fn report(
        &self,
        operation: &'static str,
        attempt: u32,
        retry_after: Duration,
        err: &(dyn std::error::Error + 'static),
    ) {
        let storage = self.0.as_str();
        tracing::warn!(
            storage,
            operation,
            attempt,
            retry_after_ms = millis(retry_after),
            error = err,
            "the storage failed, trying again"
        );
        metric!(
            monotonic_counter.moxyd.storage.retries = 1_u64,
            storage,
            operation,
        );
    }
}

fn normalize_prefix(prefix: &str) -> Option<String> {
    prefix
        .split('/')
        .all(|segment| !matches!(segment, "." | ".."))
        .then(|| join_dir([prefix]))
}

fn is_not_empty(err: &opendal::Error) -> bool {
    std::error::Error::source(err)
        .and_then(|source| source.downcast_ref::<io::Error>())
        .is_some_and(|err| err.kind() == io::ErrorKind::DirectoryNotEmpty)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prefixes() {
        for (prefix, expected) in [
            ("", Some("")),
            ("/", Some("")),
            ("prod", Some("prod/")),
            ("/a/b/", Some("a/b/")),
            ("a//b", Some("a/b/")),
            ("../a", None),
            ("a/.", None),
            ("a//..//b", None),
        ] {
            assert_eq!(normalize_prefix(prefix).as_deref(), expected, "{prefix}");
        }
    }
}
