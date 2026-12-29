//! TIFF files are often scans of hundreds of megabytes. So they are not collected
//! in memory like other images, but stored first and checked then.

use std::sync::Arc;

use bytes::{Bytes, BytesMut};
use futures::{StreamExt, TryStreamExt, future::ready, stream};
use moxyd_image::{ImageInfo, Probe, probe_parts};
use moxyd_storage::{BoxError, FileVersion, ObjectId, ObjectKey, Part, TokenName};
use tracing::{Instrument, info_span};

use super::{Input, MediaInfo, Uploaded};
use crate::{
    Inner,
    access::ImageRules,
    error::{Error, Result},
    meta::Meta,
    read::key,
    types,
};

/// What `probe_parts` asks for.
const PART_LEN: u64 = 64 << 10;

impl Inner {
    /// Before `_meta` is written, nobody can see the object. `head` is the start of
    /// the body, which was already read.
    pub(super) async fn upload_tiff(
        self: &Arc<Self>,
        object: ObjectId,
        images: &ImageRules,
        serves_orig: bool,
        token: Option<&TokenName>,
        head: Bytes,
        mut input: Input,
    ) -> Result<Uploaded> {
        let permit = self.file_uploads.try_acquire();
        let _permit = permit.map_err(|_| Error::busy("limits.file_uploads"))?;

        let orig = key(&object, Part::Orig);
        let body = stream::iter([Ok(head)]).chain(input.rest());
        self.store.write(&orig, body).await?;
        let (size, hash) = input.finish();

        let stored = async {
            let source = self
                .probe_stored(&orig, size)
                .instrument(info_span!("probe the original"))
                .await?;
            if source.pixels() > images.max_pixels.get(source.format) {
                return Err(Error::TooLarge);
            }
            let content_type = types::of_source(source.format).mime;
            let meta = Meta::new(&object, content_type, size, hash, source.into());
            self.finish(&object, &meta, token).await?;
            Ok((source, meta))
        };
        let (source, meta) = match stored.await {
            Ok(stored) => stored,
            Err(err) => {
                self.remove_failed(&object).await;
                return Err(err);
            }
        };

        // They read the original from the storage. Whoever asks for one earlier
        // waits for it.
        let content_type = types::of_source(source.format).mime;
        let made = self.made_at_upload(images, &source);
        self.make_later(&object, images, made, meta);

        Ok(Uploaded {
            object,
            content_type,
            size,
            serves_orig,
            info: MediaInfo::Image {
                width: source.width,
                height: source.height,
                variants: self.list_variants(images, &source),
            },
            repeated: None,
        })
    }

    /// The description of the image can be anywhere in the file, often at the end.
    async fn probe_stored(&self, key: &ObjectKey, size: u64) -> Result<ImageInfo> {
        let mut version = None;
        let mut parts = Vec::new();
        loop {
            match probe_parts(size, &parts)? {
                Probe::Done(info) => return Ok(info),
                Probe::Missing(position) => {
                    let part = self.read_piece(key, &mut version, position, size);
                    let part = self.store.in_time(key, PART_LEN, part).await?;
                    parts.push((position, part));
                }
            }
        }
    }

    async fn read_piece(
        &self,
        key: &ObjectKey,
        version: &mut Option<FileVersion>,
        position: u64,
        size: u64,
    ) -> Result<Bytes> {
        let range = position..size.min(position.saturating_add(PART_LEN));
        let file = match version {
            None => self.store.read(key, range).await?,
            Some(version) => {
                let file = self.store.read_part(key, version, range).await?;
                // Nobody else knows this object.
                let gone: BoxError = "the file is not there any more".into();
                file.ok_or_else(|| self.store.failed(key, gone))?
            }
        };
        *version = Some(file.version);
        let part = file.body.try_fold(BytesMut::new(), |mut part, bytes| {
            part.extend_from_slice(&bytes);
            ready(Ok(part))
        });
        Ok(part.await?.freeze())
    }
}
