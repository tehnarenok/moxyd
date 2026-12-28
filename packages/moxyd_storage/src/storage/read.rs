use std::{
    fmt,
    ops::{Bound, Range, RangeBounds},
};

use bytes::{Buf, Bytes, BytesMut};
use futures::{
    StreamExt, TryStreamExt,
    future::try_join,
    stream::{self, BoxStream},
};
use opendal::Metadata;

use super::{Bucket, backend::Backend};
use crate::{
    constants::READ_ATTEMPTS,
    crypto::{FileCipher, HEADER_LEN, Header, Keyring, Layout, MAGIC},
    error::{Error, Result},
    tree::ObjectKey,
};

/// All sizes and offsets are plaintext.
pub struct ReadObject {
    /// Full size of the file.
    pub size: u64,
    /// What `body` contains.
    pub range: Range<u64>,
    /// After an error the caller must drop the connection rather than end the
    /// response normally.
    pub body: BoxStream<'static, Result<Bytes>>,
}

impl fmt::Debug for ReadObject {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ReadObject")
            .field("size", &self.size)
            .field("range", &self.range)
            .finish_non_exhaustive()
    }
}

/// Range as asked by the caller, before the size is known.
#[derive(Clone, Copy)]
pub struct Requested {
    start: u64,
    end: Option<u64>,
}

impl Requested {
    pub fn new(range: impl RangeBounds<u64>) -> Self {
        Self {
            start: match range.start_bound() {
                Bound::Included(&start) => start,
                Bound::Excluded(&start) => start.saturating_add(1),
                Bound::Unbounded => 0,
            },
            end: match range.end_bound() {
                Bound::Included(&end) => end.checked_add(1),
                Bound::Excluded(&end) => Some(end),
                Bound::Unbounded => None,
            },
        }
    }

    fn is_whole(self) -> bool {
        self.start == 0 && self.end.is_none()
    }

    fn clamp(self, size: u64) -> Result<Range<u64>> {
        if self.start >= size && !self.is_whole() {
            return Err(Error::RangeNotSatisfiable { size });
        }

        let end = self.end.map_or(size, |end| end.min(size));
        Ok(self.start..end.max(self.start))
    }
}

/// What to fetch for a range, given the format of the file.
struct Plan {
    size: u64,
    range: Range<u64>,
    stored: Range<u64>,
    /// `None` for an unencrypted file.
    layout: Option<Layout>,
}

impl Plan {
    fn new(encrypted: bool, stored_size: u64, requested: Requested) -> Result<Self> {
        if !encrypted {
            let range = requested.clamp(stored_size)?;
            return Ok(Self {
                size: stored_size,
                stored: range.clone(),
                range,
                layout: None,
            });
        }

        let layout = Layout::new(stored_size)?;
        let range = requested.clamp(layout.size)?;
        Ok(Self {
            size: layout.size,
            stored: layout.stored_range(&layout.chunks_for(&range)),
            range,
            layout: Some(layout),
        })
    }
}

pub async fn read(
    bucket: &Bucket,
    keys: &Keyring,
    key: &ObjectKey,
    requested: Requested,
) -> Result<ReadObject> {
    let path = key.path(&bucket.backend.prefix);
    let whole = match requested.is_whole() {
        true => bucket.backend.open_whole(&path).await?,
        // What to fetch depends on the size.
        false => None,
    };
    let (meta, whole) = match whole {
        Some((meta, bytes)) => (meta, Some(bytes)),
        None => (bucket.backend.stat(&path).await?, None),
    };
    let file = StoredFile {
        backend: &bucket.backend,
        meta,
        path,
    };

    read_file(file, whole, bucket, keys, key, requested).await
}

/// Starts over if the file was replaced after `file.meta` was taken. `whole` are
/// the bytes of this version, if they are already on their way.
async fn read_file(
    mut file: StoredFile<'_>,
    mut whole: Option<StoredBytes>,
    bucket: &Bucket,
    keys: &Keyring,
    key: &ObjectKey,
    requested: Requested,
) -> Result<ReadObject> {
    let mut attempt = 1;
    loop {
        let err = match read_version(&file, whole.take(), bucket, keys, key, requested).await {
            Err(err) if attempt < READ_ATTEMPTS => err,
            result => return result,
        };

        // S3 refuses to mix two versions of a file. A filesystem does not, and
        // the result looks like damage.
        let refused = err.is_version_mismatch();
        if !refused && !matches!(err, Error::Corrupted(_)) {
            return Err(err);
        }
        let meta = bucket.backend.stat(&file.path).await?;
        if !refused && is_same_version(&file.meta, &meta) {
            return Err(err);
        }

        tracing::debug!(object = %key.object, part = ?key.part, "replaced while it was read, reading again");
        file.meta = meta;
        attempt += 1;
    }
}

fn is_same_version(a: &Metadata, b: &Metadata) -> bool {
    a.content_length() == b.content_length()
        && a.last_modified() == b.last_modified()
        && a.etag() == b.etag()
}

async fn read_version(
    file: &StoredFile<'_>,
    whole: Option<StoredBytes>,
    bucket: &Bucket,
    keys: &Keyring,
    key: &ObjectKey,
    requested: Requested,
) -> Result<ReadObject> {
    let stored_size = file.meta.content_length();

    // Only the header tells whether the file is encrypted. Assume what the
    // bucket is set to, so that the usual case needs no extra round trip.
    let assumed = bucket.encryption;
    let plan = Plan::new(assumed, stored_size, requested);
    let (header, body) = file.open_with_header(whole, plan.as_ref().ok()).await?;

    let encrypted = header.starts_with(MAGIC);
    if bucket.encryption && !encrypted && !bucket.allow_plaintext {
        return Err(Error::UnexpectedPlaintext);
    }
    let cipher = encrypted
        .then(|| {
            let header = Header::parse(&header)?;
            keys.cipher(&header, key.object.id, key.part.file_name())
        })
        .transpose()?;

    let (plan, body) = if encrypted == assumed {
        (plan?, body)
    } else {
        (Plan::new(encrypted, stored_size, requested)?, None)
    };
    let body = match body {
        Some(body) => body,
        None => file.open(plan.stored.clone()).await?,
    };

    let range = plan.range.clone();
    let body = match (cipher, plan.layout) {
        (Some(cipher), Some(layout)) => {
            Decryptor {
                body,
                cipher,
                layout,
                chunks: layout.chunks_for(&range),
                range: range.clone(),
            }
            .into_stream()
            .await?
        }
        _ => plain_stream(body, range.end - range.start).await?,
    };

    Ok(ReadObject {
        size: plan.size,
        range,
        body,
    })
}

/// One version of a stored file.
struct StoredFile<'a> {
    backend: &'a Backend,
    path: String,
    meta: Metadata,
}

impl StoredFile<'_> {
    async fn open(&self, range: Range<u64>) -> Result<StoredStream> {
        let bytes = self.backend.open(&self.path, &self.meta, range).await?;
        Ok(StoredStream::new(bytes))
    }

    /// `whole`, or else the start of the file.
    async fn open_start(&self, whole: Option<StoredBytes>, end: u64) -> Result<StoredStream> {
        match whole {
            Some(bytes) => Ok(StoredStream::new(bytes)),
            None => self.open(0..end).await,
        }
    }

    /// Returns the first bytes of the file and, if there is a plan, a stream
    /// that starts at `plan.stored`.
    async fn open_with_header(
        &self,
        whole: Option<StoredBytes>,
        plan: Option<&Plan>,
    ) -> Result<(Bytes, Option<StoredStream>)> {
        let header_end = self.meta.content_length().min(HEADER_LEN as u64);
        let header = async |whole| {
            let mut stream = self.open_start(whole, header_end).await?;
            stream.fill(header_end as usize).await?;
            Ok(stream.buf.split_to(header_end as usize).freeze())
        };

        let Some(plan) = plan else {
            return Ok((header(whole).await?, None));
        };
        let Range { start, end } = plan.stored;

        if start > header_end {
            let body = async {
                let mut stream = self.open(start..end).await?;
                // Sends the request now, in parallel with the header.
                stream.fill(usize::from(start < end)).await?;
                Ok(stream)
            };
            let (header, body) = try_join(header(None), body).await?;
            return Ok((header, Some(body)));
        }

        // Close enough to the header to take both in one request.
        let mut body = self.open_start(whole, end.max(header_end)).await?;
        body.fill(header_end as usize).await?;
        let header = Bytes::copy_from_slice(&body.buf[..header_end as usize]);
        body.buf.advance(start as usize);
        Ok((header, Some(body)))
    }
}

/// Raw bytes as stored.
pub type StoredBytes = BoxStream<'static, Result<Bytes>>;

/// With a buffer to assemble chunks.
struct StoredStream {
    inner: StoredBytes,
    buf: BytesMut,
}

impl StoredStream {
    fn new(inner: StoredBytes) -> Self {
        Self {
            inner,
            buf: BytesMut::new(),
        }
    }

    /// Buffers at least `len` bytes.
    async fn fill(&mut self, len: usize) -> Result<()> {
        while self.buf.len() < len {
            let Some(bytes) = self.inner.try_next().await? else {
                return Err(Error::Corrupted("file ended early"));
            };
            self.buf.extend_from_slice(&bytes);
        }
        Ok(())
    }

    async fn take(&mut self, len: usize) -> Result<BytesMut> {
        self.fill(len).await?;
        Ok(self.buf.split_to(len))
    }
}

async fn plain_stream(
    mut body: StoredStream,
    len: u64,
) -> Result<BoxStream<'static, Result<Bytes>>> {
    if len > 0 {
        body.fill(1).await?;
    }

    // `body` may hold more than asked for: a short range is read together with
    // the header.
    let first = body.buf.freeze();
    let rest = stream::once(async { Ok(first) }).chain(body.inner);
    let stream = stream::try_unfold((rest.boxed(), len), |(mut rest, left)| async move {
        if left == 0 {
            return Ok(None);
        }
        let Some(mut bytes) = rest.try_next().await? else {
            return Err(Error::Corrupted("file ended early"));
        };
        bytes.truncate(usize::try_from(left).unwrap_or(usize::MAX));
        let left = left - bytes.len() as u64;
        Ok(Some((bytes, (rest, left))))
    });

    Ok(stream.boxed())
}

struct Decryptor {
    body: StoredStream,
    cipher: FileCipher,
    layout: Layout,
    /// Chunks left to read.
    chunks: Range<u64>,
    range: Range<u64>,
}

impl Decryptor {
    /// Decrypts the first chunk right away.
    async fn into_stream(mut self) -> Result<BoxStream<'static, Result<Bytes>>> {
        let first = self.next().await?;
        let rest = stream::try_unfold(self, |mut this| async move {
            Ok(this.next().await?.map(|bytes| (bytes, this)))
        });

        Ok(
            stream::iter(first.filter(|bytes| !bytes.is_empty()).map(Ok))
                .chain(rest)
                .boxed(),
        )
    }

    async fn next(&mut self) -> Result<Option<Bytes>> {
        let Some(index) = self.chunks.next() else {
            return Ok(None);
        };

        let sealed = self.layout.stored_range(&(index..index + 1));
        let mut chunk = self.body.take((sealed.end - sealed.start) as usize).await?;
        self.cipher
            .open(index, self.layout.is_last(index), &mut chunk)?;

        let plain = self.layout.plain_range(index);
        chunk.truncate((self.range.end.min(plain.end) - plain.start) as usize);
        chunk.advance((self.range.start.max(plain.start) - plain.start) as usize);
        Ok(Some(chunk.freeze()))
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use tempfile::TempDir;
    use uuid::Uuid;

    use super::*;
    use crate::{
        BackendConfig, BucketConfig, EncryptionConfig, EncryptionKey, FsConfig, MediaType,
        ObjectId, Part, SecretKey, Storage, StorageConfig,
    };

    /// A filesystem cannot pin a read to one version, so a replaced file looks
    /// damaged at first.
    #[tokio::test]
    async fn file_replaced_during_a_read() {
        let dir = TempDir::new().unwrap();
        let storage = Storage::new(StorageConfig {
            storages: HashMap::from([(
                "main".into(),
                BackendConfig::Fs(FsConfig {
                    path: dir.path().into(),
                    prefix: None,
                }),
            )]),
            encryption: Some(EncryptionConfig {
                active_key: 1,
                keys: vec![EncryptionKey {
                    id: 1,
                    key: SecretKey::new([1; 32]),
                }],
            }),
            buckets: HashMap::from([(
                "bucket".into(),
                BucketConfig {
                    storage: "main".into(),
                    encryption: true,
                    allow_plaintext: false,
                },
            )]),
        })
        .unwrap();
        let key = ObjectKey {
            object: ObjectId {
                bucket: "bucket".into(),
                tenant: None,
                media: MediaType::Images,
                id: Uuid::now_v7(),
            },
            part: Part::Orig,
        };
        let write = |data: Vec<u8>| storage.write(&key, stream::iter([Ok(Bytes::from(data))]));
        let bucket = &storage.inner.buckets["bucket"];
        let path = key.path("");

        write(vec![1; 100_000]).await.unwrap();
        let old = bucket.backend.stat(&path).await.unwrap();
        write(vec![2; 200_000]).await.unwrap();

        let file = StoredFile {
            backend: &bucket.backend,
            path,
            meta: old,
        };
        let keys = &storage.inner.keys;
        let requested = Requested::new(70_000..90_000);

        let first = read_version(&file, None, bucket, keys, &key, requested).await;
        assert!(matches!(first, Err(Error::Corrupted(_))));

        let object = read_file(file, None, bucket, keys, &key, requested)
            .await
            .unwrap();
        assert_eq!(object.size, 200_000);
        let body: Vec<Bytes> = object.body.try_collect().await.unwrap();
        assert_eq!(body.concat(), [2; 20_000]);
    }
}
