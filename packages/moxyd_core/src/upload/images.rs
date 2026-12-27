use std::sync::Arc;

use bytes::Bytes;
use futures::{StreamExt, TryStreamExt, future::join, stream};
use moxyd_image::{ImageInfo, Job, Processed, probe};
use moxyd_storage::{BoxError, ObjectId, Part};
use tokio::time::timeout;

use super::{Input, MediaInfo, Uploaded, UploadedVariant};
use crate::{
    Inner,
    access::ImageRules,
    error::{Error, Result},
    meta::Meta,
    read::{Candidate, key},
    types,
};

impl Inner {
    /// Nothing is stored before the image is checked.
    pub(super) async fn upload_image(
        &self,
        object: ObjectId,
        images: &ImageRules,
        serves_orig: bool,
        size: Option<u64>,
        mut input: Input,
    ) -> Result<Uploaded> {
        let data = timeout(
            self.limits.image_upload_timeout,
            self.collect(size, &mut input),
        )
        .await
        .map_err(|_| Error::Timeout)??;
        let (size, hash) = input.finish();

        let source = probe(&data)?;
        if source.pixels() > images.max_pixels {
            return Err(Error::TooLarge);
        }
        let content_type = types::of_source(source.format).mime;

        let made: Vec<_> = images
            .variants
            .values()
            .flat_map(|choices| choices.at_upload(&source, &self.processor))
            .collect();
        let processed = self
            .process(&object, &data, images.max_pixels, &made)
            .await?;

        let meta = Meta::new(&object, content_type, size, hash, source.into());
        if let Err(err) = self
            .store_image(&object, data, processed, &made, &meta)
            .await
        {
            let clean_up = async {
                self.store.clean_up(&object).await;
                Ok(())
            };
            let _ = self
                .store
                .in_time(&key(&object, Part::Orig), clean_up)
                .await;
            return Err(err);
        }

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
        })
    }

    async fn collect(&self, size: Option<u64>, input: &mut Input) -> Result<Bytes> {
        let mut buffer = self.memory.buffer(size)?;
        while let Some(bytes) = input.next().await? {
            buffer.push(&bytes)?;
        }
        Ok(buffer.finish())
    }

    /// `None` if there is nothing to make now. Fails only if the image itself is
    /// bad: everything else is made at the first request.
    async fn process(
        &self,
        object: &ObjectId,
        data: &Bytes,
        max_pixels: u64,
        made: &[Arc<Candidate>],
    ) -> Result<Option<Processed>> {
        if made.is_empty() {
            return Ok(None);
        }
        let job = Job {
            outputs: made
                .iter()
                .map(|candidate| candidate.output.clone())
                .collect(),
            max_pixels,
        };
        match self
            .processor
            .process(stream::iter([Ok(data.clone())]), job)
            .await
        {
            Ok(processed) => Ok(Some(processed)),
            Err(err) => match err {
                moxyd_image::Error::InvalidImage(_) | moxyd_image::Error::UnsupportedFormat => {
                    Err(err.into())
                }
                err => {
                    let error = &err as &dyn std::error::Error;
                    tracing::warn!(?object, error, "an upload goes on without its variants");
                    Ok(None)
                }
            },
        }
    }

    /// `_orig` and the variants at once, then `_meta`.
    async fn store_image(
        &self,
        object: &ObjectId,
        data: Bytes,
        processed: Option<Processed>,
        made: &[Arc<Candidate>],
        meta: &Meta,
    ) -> Result<()> {
        let orig = self.write_part(object, Part::Orig, vec![data]);
        let variants = async {
            let Some(processed) = processed else {
                return;
            };
            // Every result is written as soon as it is ready, so that its memory
            // is returned early.
            processed
                .images
                .for_each_concurrent(None, |image| async {
                    if let Err(err) = self.write_variant(object, made, image).await
                        && !err.is_logged()
                    {
                        let error = &err as &dyn std::error::Error;
                        tracing::warn!(?object, error, "a variant was not stored");
                    }
                })
                .await;
        };
        let (orig, ()) = join(orig, variants).await;
        orig?;

        let key = key(object, Part::Meta);
        self.store
            .in_time(&key, self.write_meta(object, meta))
            .await
    }

    async fn write_variant(
        &self,
        object: &ObjectId,
        made: &[Arc<Candidate>],
        image: moxyd_image::Result<moxyd_image::ProcessedImage>,
    ) -> Result<()> {
        // The error does not say which one it was.
        let image = image.map_err(|err| self.store.image_failed(object, None, err))?;
        let file = made[image.index].file.clone();
        let chunks = image.body.try_collect().await;
        let chunks = chunks.map_err(|err| self.store.image_failed(object, Some(&file), err))?;
        self.write_part(object, Part::Variant(file), chunks).await
    }

    async fn write_part(&self, object: &ObjectId, part: Part, chunks: Vec<Bytes>) -> Result<()> {
        let key = key(object, part);
        let body = stream::iter(chunks.into_iter().map(Ok::<_, BoxError>));
        self.store.in_time(&key, self.store.write(&key, body)).await
    }

    fn list_variants(&self, images: &ImageRules, source: &ImageInfo) -> Vec<UploadedVariant> {
        let mut variants: Vec<_> = images
            .variants
            .iter()
            .map(|(name, choices)| UploadedVariant {
                name: name.clone(),
                formats: choices
                    .for_image(source, &self.processor)
                    .iter()
                    .map(|candidate| candidate.output.format)
                    .collect(),
            })
            .filter(|variant| !variant.formats.is_empty())
            .collect();
        variants.sort_by(|a, b| a.name.cmp(&b.name));
        variants
    }
}
