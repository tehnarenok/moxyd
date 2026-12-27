//! Originals as they were uploaded, for commands on the server itself. Without
//! any check of access: nothing that a client can reach may call this.

use std::{fmt, sync::Arc};

use bytes::Bytes;
use futures::{
    StreamExt, TryStreamExt,
    stream::{self, BoxStream},
};
use moxyd_storage::{ObjectId, Part};
use sha2::{Digest, Sha256};

use crate::{Inner, error::Result, meta::Meta, read::key, types};

/// An object that exists.
pub struct Original {
    inner: Arc<Inner>,
    object: ObjectId,
    meta: Arc<Meta>,
}

impl Original {
    pub(crate) async fn find(inner: Arc<Inner>, object: ObjectId) -> Result<Self> {
        let meta = inner.store.load_meta(&object).await?;
        Ok(Self {
            inner,
            object,
            meta,
        })
    }

    pub fn size(&self) -> u64 {
        self.meta.size
    }

    /// `None` for an unknown type.
    pub fn extension(&self) -> Option<&'static str> {
        types::by_mime(&self.meta.content_type).map(|file| file.extension)
    }

    /// Compares size and SHA-256 with `_meta`. They are known only at the end, so
    /// what was read is right only if the stream ends without an error.
    pub async fn read(self) -> Result<BoxStream<'static, Result<Bytes>>> {
        let key = key(&self.object, Part::Orig);
        let body = self.inner.store.read(&key, ..).await?.body;

        let state = (body, Sha256::new(), 0);
        let checked = stream::try_unfold(state, move |(mut body, mut hash, size)| {
            let (key, inner, meta) = (key.clone(), self.inner.clone(), self.meta.clone());
            async move {
                match body.try_next().await? {
                    Some(bytes) => {
                        hash.update(&bytes);
                        let size = size + bytes.len() as u64;
                        Ok(Some((bytes, (body, hash, size))))
                    }
                    None if meta.describes(size, hash.finalize()) => Ok(None),
                    None => Err(inner
                        .store
                        .failed(&key, "the content is not the one that was uploaded")),
                }
            }
        });
        Ok(checked.boxed())
    }
}

impl fmt::Debug for Original {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Original")
            .field("object", &self.object)
            .finish_non_exhaustive()
    }
}
