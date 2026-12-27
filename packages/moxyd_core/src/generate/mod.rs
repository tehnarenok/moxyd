//! Makes a variant that is not in the storage yet, once for all who ask.

use std::{
    collections::HashMap,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
};

use bytes::Bytes;
use futures::{StreamExt, TryStreamExt, stream};
use moxyd_image::{Job, ProcessedImage};
use moxyd_storage::{BoxError, ObjectId, Part};
use tokio::{
    sync::{OwnedSemaphorePermit, Semaphore, watch},
    time::timeout,
};

use crate::{
    Inner,
    error::{Error, Result},
    meta::Meta,
    read::{Candidate, Choices, key},
};

/// An object and the file name of a variant.
type Key = (ObjectId, String);
/// `None` until the task is done.
type Progress = Option<Result<Outcome>>;

pub struct Generation {
    pub object: ObjectId,
    pub candidate: Arc<Candidate>,
    pub choices: Arc<Choices>,
    pub max_pixels: u64,
    /// If it is already known.
    pub meta: Option<Arc<Meta>>,
}

#[derive(Clone)]
pub enum Outcome {
    Image(Encoded),
    /// This image never becomes this file: the format is not in the list for
    /// its source, or does not fit.
    Unfit(Arc<Meta>),
    /// Another task has stored it after the storage said that there is none.
    Stored,
}

/// Keeps a part of the memory of `moxyd_image` until the last copy is dropped.
#[derive(Clone)]
pub struct Encoded {
    pub size: u64,
    pub chunks: Vec<Bytes>,
}

/// Generations that others can wait for.
#[derive(Default)]
pub struct Running(Mutex<HashMap<Key, watch::Receiver<Progress>>>);

impl Running {
    fn lock(&self) -> MutexGuard<'_, HashMap<Key, watch::Receiver<Progress>>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    #[cfg(test)]
    pub fn len(&self) -> usize {
        self.lock().len()
    }

    #[cfg(test)]
    pub fn is_empty(&self) -> bool {
        self.lock().is_empty()
    }
}

/// How often a generation is tried if there is not enough memory for images.
/// Not without end: an unusual image could need more than there ever is.
const ATTEMPTS: usize = 5;

/// Where generations wait, first come, first served. Whoever waits here holds
/// nothing that others need, so this cannot block forever.
pub struct Line {
    /// One permit per generation that has no turn yet.
    places: Arc<Semaphore>,
    /// One permit per generation that reads or processes an original.
    turns: Semaphore,
}

impl Line {
    pub fn new(turns: usize, places: usize) -> Self {
        Self {
            places: Arc::new(Semaphore::new(places)),
            turns: Semaphore::new(turns.min(Semaphore::MAX_PERMITS)),
        }
    }

    /// Everyone who waits, now or later, gets `Busy`.
    pub fn close(&self) {
        self.turns.close();
    }
}

/// Removes its key from `Running` when dropped, also after a panic.
struct Entry {
    inner: Arc<Inner>,
    key: Key,
}

impl Drop for Entry {
    fn drop(&mut self) {
        self.inner.running.lock().remove(&self.key);
    }
}

impl Inner {
    /// Waits for the running task of this file, or starts one, but not longer
    /// than `variant_wait`. The task goes on if nobody waits any more.
    pub async fn generate(self: &Arc<Self>, generation: Generation) -> Result<Outcome> {
        let mut progress = self.join_or_start(generation)?;
        let done = progress.wait_for(Option::is_some);
        let done = timeout(self.limits.variant_wait, done).await;
        // Took too long, or was stopped by `shutdown`.
        let result = done.ok().and_then(|done| done.ok()?.clone());
        result.unwrap_or(Err(Error::Busy))
    }

    /// Makes a variant for which nobody waits. If the line is full, it is made
    /// at the first request.
    pub fn generate_later(self: &Arc<Self>, generation: Generation) {
        let _ = self.join_or_start(generation);
    }

    fn join_or_start(
        self: &Arc<Self>,
        generation: Generation,
    ) -> Result<watch::Receiver<Progress>> {
        let key = (generation.object.clone(), generation.candidate.file.clone());
        // Held until the entry is there, so that nobody starts a second task,
        // and a task that is already done waits before it removes the entry.
        let mut running = self.running.lock();
        if let Some(progress) = running.get(&key) {
            return Ok(progress.clone());
        }

        let place = self.line.places.clone().try_acquire_owned();
        let place = place.map_err(|_| Error::Busy)?;
        let (sender, progress) = watch::channel(None);
        let inner = self.clone();
        let entry_key = key.clone();
        self.tasks.spawn(async move {
            let entry = Entry {
                inner: inner.clone(),
                key: entry_key,
            };
            inner.run(generation, entry, sender, place).await;
        })?;
        running.insert(key, progress.clone());
        Ok(progress)
    }

    async fn run(
        &self,
        generation: Generation,
        entry: Entry,
        sender: watch::Sender<Progress>,
        place: OwnedSemaphorePermit,
    ) {
        let image = match self.make(&generation, place).await {
            Ok(Outcome::Image(image)) => image,
            // Not remembered: the next request tries again.
            other => {
                drop(entry);
                sender.send_replace(Some(other));
                return;
            }
        };
        sender.send_replace(Some(Ok(Outcome::Image(image.clone()))));

        // Nobody waits for the write, and its error is already logged. The entry
        // stays until it ends, otherwise a request in between would start again.
        let key = key(
            &generation.object,
            Part::Variant(generation.candidate.file.clone()),
        );
        let body = stream::iter(image.chunks.into_iter().map(Ok::<_, BoxError>));
        let _ = self.store.in_time(&key, self.store.write(&key, body)).await;
        drop(entry);
    }

    async fn make(&self, generation: &Generation, place: OwnedSemaphorePermit) -> Result<Outcome> {
        let Generation {
            object,
            candidate,
            choices,
            max_pixels,
            meta,
        } = generation;

        let meta = match meta {
            Some(meta) => meta.clone(),
            None => {
                let load = self.store.load_meta(object);
                self.store.in_time(&key(object, Part::Meta), load).await?
            }
        };
        let source = meta.image().ok_or_else(|| self.not_an_image(object))?;
        let candidates = choices.for_image(&source, &self.processor);
        if !candidates.contains(candidate) {
            return Ok(Outcome::Unfit(meta));
        }

        // The limit can be lower than at the upload. Then the original would be read
        // at every request, only to be refused.
        if source.pixels() > *max_pixels {
            return Err(Error::TooLarge);
        }

        // Once more: the answer that led here can be older than the end of another
        // generation. Then all of this work would be repeated.
        let key = key(object, Part::Variant(candidate.file.clone()));
        let stored = self.store.in_time(&key, self.store.read(&key, ..)).await;
        match stored {
            Ok(_) => return Ok(Outcome::Stored),
            Err(Error::NotFound) => {}
            Err(err) => return Err(err),
        }

        let mut place = Some(place);
        let mut attempt = 1;
        loop {
            match self.in_turn(generation, meta.size, &mut place).await {
                // Nothing is held any more, so it can wait once more.
                Err(moxyd_image::Error::Busy) if attempt < ATTEMPTS => attempt += 1,
                Ok(image) => return image.map(Outcome::Image),
                Err(err) => {
                    let file = Some(candidate.file.as_str());
                    return Err(self.store.image_failed(object, file, err));
                }
            }
        }
    }

    /// Waits for a turn, then for a place in the image queue, and then for the
    /// memory of the whole original, always in this order. The outer error is one
    /// of `moxyd_image`.
    async fn in_turn(
        &self,
        generation: &Generation,
        size: u64,
        place: &mut Option<OwnedSemaphorePermit>,
    ) -> moxyd_image::Result<Result<Encoded>> {
        let Ok(_turn) = self.line.turns.acquire().await else {
            // Closed by `shutdown`.
            return Ok(Err(Error::Busy));
        };
        // Does not wait in the line any more.
        place.take();

        let queue = self.processor.place().await?;
        let source = match self.load_source(&generation.object, size).await {
            Ok(source) => source,
            Err(err) => return Ok(Err(err)),
        };
        let job = Job {
            outputs: vec![generation.candidate.output.clone()],
            max_pixels: generation.max_pixels,
        };
        let input = stream::iter([Ok(source)]);
        let mut processed = self.processor.process_at(queue, input, job).await?;
        let Some(image) = processed.images.next().await else {
            // One output gives one result, unless its thread died.
            let reason: BoxError = "the image task gave no result".into();
            return Ok(Err(Error::InvalidImage(reason.into())));
        };
        let ProcessedImage { size, body, .. } = image?;
        let chunks = body.try_collect().await?;
        Ok(Ok(Encoded { size, chunks }))
    }

    /// The whole original, within `source_memory`.
    async fn load_source(&self, object: &ObjectId, size: u64) -> Result<Bytes> {
        let mut buffer = self.source_memory.wait_for_buffer(size).await?;
        let key = key(object, Part::Orig);
        let read = async {
            let mut file = self.store.read(&key, ..).await?;
            while let Some(bytes) = file.body.try_next().await? {
                buffer.push(&bytes)?;
            }
            Ok(buffer.finish())
        };
        self.store.in_time(&key, read).await
    }
}
