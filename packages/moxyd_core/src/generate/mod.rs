//! Makes a variant that is not in the storage yet, once for all who ask.

use std::{
    collections::HashMap,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
};

use bytes::Bytes;
use futures::{StreamExt, TryStreamExt, stream};
use moxyd_image::Job;
use moxyd_storage::{BoxError, ObjectId, Part};
use tokio::sync::watch;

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
    pub fn is_empty(&self) -> bool {
        self.lock().is_empty()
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
    /// Waits for the running task of this file, or starts one. The task goes on
    /// if nobody waits any more.
    pub async fn generate(self: &Arc<Self>, generation: Generation) -> Result<Outcome> {
        let mut progress = self.join_or_start(generation)?;
        match progress.wait_for(Option::is_some).await.as_deref() {
            Ok(Some(result)) => result.clone(),
            // Stopped by `shutdown`.
            _ => Err(Error::Busy),
        }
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

        let (sender, progress) = watch::channel(None);
        let inner = self.clone();
        let entry_key = key.clone();
        self.tasks.spawn(async move {
            let entry = Entry {
                inner: inner.clone(),
                key: entry_key,
            };
            inner.run(generation, entry, sender).await;
        })?;
        running.insert(key, progress.clone());
        Ok(progress)
    }

    async fn run(&self, generation: Generation, entry: Entry, sender: watch::Sender<Progress>) {
        let image = match self.make(&generation).await {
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

    async fn make(&self, generation: &Generation) -> Result<Outcome> {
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

        let source = self.load_source(object, meta.size).await?;
        let job = Job {
            outputs: vec![candidate.output.clone()],
            max_pixels: *max_pixels,
        };
        let input = stream::iter([Ok(source)]);
        let failed = |err| self.store.image_failed(object, Some(&candidate.file), err);
        let processed = self.processor.process(input, job).await;
        let mut processed = processed.map_err(failed)?;
        let image = processed.images.next().await;
        // One output gives one result, unless its thread died.
        let image = image.ok_or_else(|| {
            let reason: BoxError = "the image task gave no result".into();
            Error::InvalidImage(reason.into())
        })?;
        let image = image.map_err(failed)?;
        Ok(Outcome::Image(Encoded {
            size: image.size,
            chunks: image.body.try_collect().await.map_err(failed)?,
        }))
    }

    /// The whole original, within `source_memory`.
    async fn load_source(&self, object: &ObjectId, size: u64) -> Result<Bytes> {
        let mut buffer = self.memory.buffer(Some(size))?;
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
