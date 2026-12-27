//! From an allowed request to a stream.

mod choice;

use std::{
    fmt,
    ops::{Range, RangeBounds},
    sync::Arc,
    time::SystemTime,
};

use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use bytes::Bytes;
use futures::{
    StreamExt,
    future::join,
    stream::{self, BoxStream},
};
use moxyd_storage::{MediaType, ObjectId, ObjectKey, Part};
use moxyd_types::{ORIG_NAME, metric};
use sha2::{Digest, Sha256};
use uuid::Uuid;

pub use self::choice::{Candidate, Choices, Wanted};
use crate::{
    Inner,
    access::GrantedBy,
    error::{Error, Result},
    generate::{Generation, Outcome},
    meta::Meta,
    types,
};

/// Something that may be read. It is not known yet whether it exists.
pub struct Found {
    inner: Arc<Inner>,
    object: ObjectId,
    grant: GrantedBy,
    expires_at: Option<SystemTime>,
    etag: Option<String>,
    content: Content,
}

/// What a request may read.
#[derive(Debug)]
pub enum Content {
    Orig,
    Variant { wanted: Wanted, max_pixels: u64 },
}

pub struct Read {
    pub etag: String,
    pub content_type: String,
    pub media: MediaType,
    /// For the name of a download. `None` for an unknown type.
    pub extension: Option<&'static str>,
    /// Full size of the file.
    pub size: u64,
    /// What `body` contains.
    pub range: Range<u64>,
    /// Read from the storage while it is sent. After an error the connection
    /// must be dropped, not ended normally.
    pub body: BoxStream<'static, Result<Bytes>>,
}

impl Found {
    pub(crate) fn new(
        inner: Arc<Inner>,
        object: ObjectId,
        grant: GrantedBy,
        expires_at: Option<SystemTime>,
        content: Content,
    ) -> Self {
        let etag = match &content {
            Content::Orig => Some(etag(object.id, ORIG_NAME)),
            Content::Variant { wanted, .. } => wanted
                .known()
                .map(|candidate| etag(object.id, &candidate.file)),
        };
        Self {
            inner,
            object,
            grant,
            expires_at,
            etag,
            content,
        }
    }

    /// Without quotes. `None` if the format depends on the uploaded image.
    /// `Read::etag` can differ and is always right.
    pub fn etag(&self) -> Option<&str> {
        self.etag.as_deref()
    }

    pub fn grant(&self) -> GrantedBy {
        self.grant
    }

    /// When the object or the access ends, whichever is first.
    pub fn expires_at(&self) -> Option<SystemTime> {
        self.expires_at
    }

    /// Resolves when the headers are known. Variants ignore `range` and are
    /// always returned whole. A missing one is generated.
    pub async fn read(self, range: impl RangeBounds<u64>) -> Result<Read> {
        let Self {
            inner,
            object,
            content,
            ..
        } = self;
        match content {
            Content::Orig => inner.read_orig(object, range).await,
            Content::Variant { wanted, max_pixels } => {
                inner.read_variant(object, wanted, max_pixels).await
            }
        }
    }
}

impl Inner {
    async fn read_orig(&self, object: ObjectId, range: impl RangeBounds<u64>) -> Result<Read> {
        let key = key(&object, Part::Orig);
        let (meta, file) = join(self.store.load_meta(&object), self.store.read(&key, range)).await;
        // First, because without it the object does not exist.
        let (meta, file) = (meta?, file?);

        Ok(Read {
            etag: etag(object.id, ORIG_NAME),
            extension: types::by_mime(&meta.content_type).map(|file| file.extension),
            content_type: meta.content_type.clone(),
            media: object.media,
            size: file.size,
            range: file.range,
            body: file.body,
        })
    }

    async fn read_variant(
        self: &Arc<Self>,
        object: ObjectId,
        wanted: Wanted,
        max_pixels: u64,
    ) -> Result<Read> {
        let (bucket, variant) = (object.bucket.clone(), wanted.choices.name.clone());
        let count = |source: &'static str| {
            metric!(
                monotonic_counter.moxyd.variant.reads = 1_u64,
                bucket,
                variant,
                source,
            );
        };
        let mut meta = None;
        let mut candidate = match wanted.known() {
            Some(candidate) => candidate,
            None => {
                let loaded = self.store.load_meta(&object).await?;
                let candidate = self.choose(&object, &wanted, &loaded)?;
                meta = Some(loaded);
                candidate
            }
        };

        // The second candidate is chosen with `_meta`, so it always fits. Another
        // round is needed only if the file appeared in the meantime.
        loop {
            let found = |size, body| {
                let file = types::of_output(candidate.output.format);
                Read {
                    etag: etag(object.id, &candidate.file),
                    content_type: file.mime.into(),
                    media: object.media,
                    extension: Some(file.extension),
                    size,
                    range: 0..size,
                    body,
                }
            };

            let key = key(&object, Part::Variant(candidate.file.clone()));
            match self.store.read(&key, ..).await {
                Ok(file) => {
                    count("storage");
                    return Ok(found(file.size, file.body));
                }
                Err(Error::NotFound) => {}
                Err(err) => return Err(err),
            }

            let generation = Generation {
                object: object.clone(),
                candidate: candidate.clone(),
                choices: wanted.choices.clone(),
                max_pixels,
                meta: meta.take(),
            };
            match self.generate(generation).await? {
                Outcome::Image(image) => {
                    count("made");
                    let body = stream::iter(image.chunks.into_iter().map(Ok)).boxed();
                    return Ok(found(image.size, body));
                }
                Outcome::Unfit(loaded) => {
                    candidate = self.choose(&object, &wanted, &loaded)?;
                    meta = Some(loaded);
                }
                Outcome::Stored => {}
            }
        }
    }

    fn choose(&self, object: &ObjectId, wanted: &Wanted, meta: &Meta) -> Result<Arc<Candidate>> {
        let image = meta.image().ok_or_else(|| self.not_an_image(object))?;
        wanted
            .choose(&image, &self.processor)
            .ok_or(Error::NotFound)
    }

    pub fn not_an_image(&self, object: &ObjectId) -> Error {
        let key = key(object, Part::Meta);
        self.store
            .failed(&key, "the metadata does not describe an image")
    }
}

pub fn key(object: &ObjectId, part: Part) -> ObjectKey {
    ObjectKey {
        object: object.clone(),
        part,
    }
}

/// A hash of the name, so it needs no storage. It is still a strong one: the
/// name has a fingerprint of all settings, and originals never change.
fn etag(id: Uuid, file: &str) -> String {
    let hash = Sha256::digest(format!("{}/{file}", id.hyphenated()));
    URL_SAFE_NO_PAD.encode(&hash[..16])
}

impl fmt::Debug for Found {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Found")
            .field("object", &self.object)
            .field("grant", &self.grant)
            .field("expires_at", &self.expires_at)
            .field("etag", &self.etag)
            .finish_non_exhaustive()
    }
}

impl fmt::Debug for Read {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Read")
            .field("etag", &self.etag)
            .field("content_type", &self.content_type)
            .field("size", &self.size)
            .field("range", &self.range)
            .finish_non_exhaustive()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Computed in Python. A change would make every client load everything again.
    #[test]
    fn etag_vector() {
        let id = "01a2a995-da60-7abc-8def-0123456789ab".parse().unwrap();
        assert_eq!(etag(id, "_orig"), "o8BhA20MQktFD777hWkNgQ");
        assert_ne!(etag(id, "_orig"), etag(id, "small_1f9c03ab.webp"));
    }
}
