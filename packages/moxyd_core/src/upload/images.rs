use std::{
    collections::HashSet,
    sync::{Arc, Mutex, PoisonError},
};

use bytes::Bytes;
use futures::{StreamExt, TryStreamExt, future::join, stream};
use moxyd_image::{ImageInfo, Job, Processed, probe};
use moxyd_storage::{BoxError, ObjectId, Part, TokenName};
use tokio::time::timeout;
use tracing::{Instrument, info_span};

use super::{Input, MediaInfo, Uploaded, UploadedVariant};
use crate::{
    Inner,
    access::ImageRules,
    error::{Error, Result},
    generate::Generation,
    meta::Meta,
    read::{Candidate, Choices, key},
    types,
};

/// A variant that is made at the upload.
struct Made {
    choices: Arc<Choices>,
    candidate: Arc<Candidate>,
}

/// What became of the variants.
#[derive(Default)]
struct Outcome {
    /// Names of files.
    stored: HashSet<String>,
    /// Whether some are missing only because there was too much to do.
    was_busy: bool,
}

impl Inner {
    /// Nothing is stored before the image is checked.
    pub(super) async fn upload_image(
        self: &Arc<Self>,
        object: ObjectId,
        images: &ImageRules,
        serves_orig: bool,
        token: Option<&TokenName>,
        size: Option<u64>,
        mut input: Input,
    ) -> Result<Uploaded> {
        let data = timeout(
            self.limits.image_upload_timeout,
            self.collect(size, &mut input),
        )
        .instrument(info_span!("receive body"))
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
            .flat_map(|choices| {
                let candidates = choices.at_upload(&source, &self.processor);
                candidates.into_iter().map(|candidate| Made {
                    choices: choices.clone(),
                    candidate,
                })
            })
            .collect();
        let outcome = Mutex::new(Outcome::default());
        let processed = self
            .process(&object, &data, images.max_pixels, &made, &outcome)
            .await?;

        let meta = Meta::new(&object, content_type, size, hash, source.into());
        let stored = async {
            self.store_image(&object, data, processed, &made, &outcome)
                .await?;
            self.finish(&object, &meta, token).await
        };
        if let Err(err) = stored.await {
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
        let outcome = outcome.into_inner().unwrap_or_else(PoisonError::into_inner);
        self.make_missing(&object, images, made, meta, &outcome);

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

    /// Variants that were left out because there was too much to do. They read the
    /// original from the storage again, so nothing is held while they wait.
    fn make_missing(
        self: &Arc<Self>,
        object: &ObjectId,
        images: &ImageRules,
        made: Vec<Made>,
        meta: Meta,
        outcome: &Outcome,
    ) {
        if !outcome.was_busy {
            return;
        }
        let meta = Arc::new(meta);
        for Made { choices, candidate } in made {
            if !outcome.stored.contains(&candidate.file) {
                self.generate_later(Generation {
                    object: object.clone(),
                    candidate,
                    choices,
                    max_pixels: images.max_pixels,
                    meta: Some(meta.clone()),
                });
            }
        }
    }

    async fn collect(&self, size: Option<u64>, input: &mut Input) -> Result<Bytes> {
        let mut buffer = self.upload_memory.buffer(size)?;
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
        made: &[Made],
        outcome: &Mutex<Outcome>,
    ) -> Result<Option<Processed>> {
        if made.is_empty() {
            return Ok(None);
        }
        let job = Job {
            outputs: made
                .iter()
                .map(|made| made.candidate.output.clone())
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
                moxyd_image::Error::Busy => {
                    tracing::debug!(%object, "too many images, the variants are made later");
                    lock(outcome).was_busy = true;
                    Ok(None)
                }
                err => {
                    let error = &err as &dyn std::error::Error;
                    tracing::warn!(%object, error, "an upload goes on without its variants");
                    Ok(None)
                }
            },
        }
    }

    /// `_orig` and the variants at once.
    async fn store_image(
        &self,
        object: &ObjectId,
        data: Bytes,
        processed: Option<Processed>,
        made: &[Made],
        outcome: &Mutex<Outcome>,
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
                    match self.write_variant(object, made, image).await {
                        Ok(file) => {
                            lock(outcome).stored.insert(file);
                        }
                        Err(Error::Busy) => lock(outcome).was_busy = true,
                        Err(err) if err.is_logged() => {}
                        Err(err) => {
                            let error = &err as &dyn std::error::Error;
                            tracing::warn!(%object, error, "a variant was not stored");
                        }
                    }
                })
                .await;
        };
        let (orig, ()) = join(orig, variants).await;
        orig
    }

    /// Returns the name of the file.
    async fn write_variant(
        &self,
        object: &ObjectId,
        made: &[Made],
        image: moxyd_image::Result<moxyd_image::ProcessedImage>,
    ) -> Result<String> {
        // The error does not say which one it was.
        let image = image.map_err(|err| self.store.image_failed(object, None, err))?;
        let file = made[image.index].candidate.file.clone();
        let chunks = image.body.try_collect().await;
        let chunks = chunks.map_err(|err| self.store.image_failed(object, Some(&file), err))?;
        self.write_part(object, Part::Variant(file.clone()), chunks)
            .await?;
        Ok(file)
    }

    async fn write_part(&self, object: &ObjectId, part: Part, chunks: Vec<Bytes>) -> Result<()> {
        let key = key(object, part);
        let body = stream::iter(chunks.into_iter().map(Ok::<_, BoxError>));
        self.store.in_time(&key, self.store.write(&key, body)).await
    }

    pub(super) fn list_variants(
        &self,
        images: &ImageRules,
        source: &ImageInfo,
    ) -> Vec<UploadedVariant> {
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

fn lock(outcome: &Mutex<Outcome>) -> std::sync::MutexGuard<'_, Outcome> {
    outcome.lock().unwrap_or_else(PoisonError::into_inner)
}
