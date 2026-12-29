//! From an allowed request to a stream.

mod choice;
mod tiles;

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
use moxyd_types::{ORIG_NAME, Tile, metric};
use sha2::{Digest, Sha256};
use uuid::Uuid;

pub use self::choice::{Candidate, Choices, Wanted};
use self::tiles::StoredTile;
use crate::{
    Inner,
    access::GrantedBy,
    config::SourceLimit,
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
    Variant {
        wanted: Wanted,
        max_pixels: SourceLimit,
    },
    /// What a viewer has to know about the tiles of a variant, as JSON.
    TilesInfo(Arc<Choices>),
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
                .map(|candidate| etag_of(object.id, &candidate, wanted)),
            // Depends on the image and on the limits.
            Content::TilesInfo(_) => None,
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

    /// Resolves when the headers are known. Variants and tiles ignore `range` and
    /// are always returned whole. A missing one is generated.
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
            Content::TilesInfo(choices) => inner.read_tiles_info(object, &choices).await,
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
        max_pixels: SourceLimit,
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
                    etag: etag_of(object.id, &candidate, &wanted),
                    content_type: file.mime.into(),
                    media: object.media,
                    extension: Some(file.extension),
                    size,
                    range: 0..size,
                    body,
                }
            };

            // A viewer asks for many tiles of the same file at once.
            let running = match wanted.tile {
                Some(_) => self.wait_if_running(&object, &candidate.file).await,
                None => None,
            };
            let outcome = match running {
                Some(outcome) => outcome?,
                None => {
                    let key = key(&object, Part::Variant(candidate.file.clone()));
                    if let Some((size, body)) = self.read_stored(&key, wanted.tile).await? {
                        count("storage");
                        return Ok(found(size, body));
                    }
                    let generation = Generation {
                        object: object.clone(),
                        candidate: candidate.clone(),
                        choices: wanted.choices.clone(),
                        max_pixels,
                        meta: meta.take(),
                    };
                    self.generate(generation).await?
                }
            };
            match outcome {
                Outcome::Image(image) => {
                    let (size, body) = match wanted.tile {
                        Some(tile) => image.tile(tile)?,
                        None => {
                            let body = stream::iter(image.chunks.into_iter().map(Ok));
                            (image.size, body.boxed())
                        }
                    };
                    count("made");
                    return Ok(found(size, body));
                }
                Outcome::Unfit(loaded) => {
                    candidate = self.choose(&object, &wanted, &loaded)?;
                    meta = Some(loaded);
                }
                Outcome::Stored => {}
            }
        }
    }

    /// The whole file or one tile of it, and its size. `None` if there is no file.
    async fn read_stored(&self, key: &ObjectKey, tile: Option<Tile>) -> Result<Option<StoredTile>> {
        if let Some(tile) = tile {
            return self.store.read_tile(key, tile).await;
        }
        match self.store.read(key, ..).await {
            Ok(file) => Ok(Some((file.size, file.body))),
            Err(Error::NotFound) => Ok(None),
            Err(err) => Err(err),
        }
    }

    /// The same as in the answer of the upload. Reads only `_meta`.
    async fn read_tiles_info(&self, object: ObjectId, choices: &Choices) -> Result<Read> {
        let meta = self.store.load_meta(&object).await?;
        let image = meta.image().ok_or_else(|| self.not_an_image(&object))?;
        let variant = self.describe(choices, &image).ok_or(Error::NotFound)?;
        let json = variant.to_json();
        let size = json.len() as u64;
        Ok(Read {
            etag: etag(object.id, &String::from_utf8_lossy(&json)),
            content_type: "application/json".into(),
            media: object.media,
            extension: Some("json"),
            size,
            range: 0..size,
            body: stream::iter([Ok(json)]).boxed(),
        })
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

fn etag_of(id: Uuid, candidate: &Candidate, wanted: &Wanted) -> String {
    match wanted.tile {
        Some(tile) => etag(id, &format!("{}/{tile}", candidate.file)),
        None => etag(id, &candidate.file),
    }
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
