//! Makes a variant that is not in the storage yet, once for all who ask.

use std::{
    collections::HashMap,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    time::{Duration, Instant},
};

use bytes::Bytes;
use futures::{StreamExt, TryStreamExt, stream};
use moxyd_image::{Job, ProcessedImage};
use moxyd_storage::{BoxError, ObjectId, Part};
use moxyd_types::{
    metric,
    metrics::{Counted, millis},
};
use tokio::{
    sync::{OwnedSemaphorePermit, Semaphore, SemaphorePermit, watch},
    task::yield_now,
    time::timeout,
};
use tracing::{Instrument, Span, debug, field::Empty, info_span};

use crate::{
    Inner,
    config::SourceLimit,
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
    pub max_pixels: SourceLimit,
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
pub struct Running(Mutex<HashMap<Key, Task>>);

#[derive(Clone)]
struct Task {
    progress: watch::Receiver<Progress>,
    span: Span,
}

impl Running {
    fn lock(&self) -> MutexGuard<'_, HashMap<Key, Task>> {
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

/// Where generations wait, first come, first served. Whoever waits for a turn
/// holds no memory, and permits are always taken in the order `tiles`, `large`,
/// `turns`, so this cannot block forever.
pub struct Line {
    /// One permit per generation that has no turn yet.
    places: Arc<Semaphore>,
    /// One permit per generation that reads or processes an original.
    turns: Semaphore,
    /// One permit: cutting tiles can take minutes, and a few of these would take
    /// all turns and all memory from ordinary images.
    tiles: Semaphore,
    /// One permit for originals that need more than half of `source_memory`. A
    /// second one would wait for the first, and all others behind it.
    large: Semaphore,
}

impl Line {
    pub fn new(turns: usize, places: usize) -> Self {
        Self {
            places: Arc::new(Semaphore::new(places)),
            turns: Semaphore::new(turns.min(Semaphore::MAX_PERMITS)),
            tiles: Semaphore::new(1),
            large: Semaphore::new(1),
        }
    }

    /// Everyone who waits, now or later, gets `Busy`.
    pub fn close(&self) {
        self.tiles.close();
        self.large.close();
        self.turns.close();
    }
}

/// `None` if it is not needed. An error if the line was closed by `shutdown`.
async fn permit(
    semaphore: &Semaphore,
    is_needed: bool,
    span: impl FnOnce() -> Span,
) -> Result<Option<SemaphorePermit<'_>>> {
    if !is_needed {
        return Ok(None);
    }
    let permit = semaphore.acquire().instrument(span()).await;
    permit.map(Some).map_err(|_| Error::Busy)
}

/// Of a generation that has no turn yet.
struct Place {
    _permit: OwnedSemaphorePermit,
    _counted: Counted,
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
        let task = self.join_or_start(generation)?;
        self.wait_for(task).await
    }

    /// `None` if this file is not being made or stored right now.
    pub async fn wait_if_running(&self, object: &ObjectId, file: &str) -> Option<Result<Outcome>> {
        let key = (object.clone(), file.to_owned());
        let task = self.running.lock().get(&key).cloned();
        Some(self.wait_for(task?).await)
    }

    async fn wait_for(&self, Task { mut progress, span }: Task) -> Result<Outcome> {
        let wait = info_span!("wait for variant");
        // The task can belong to the trace of another request.
        wait.follows_from(&span);
        // Otherwise it would last until everybody has stopped waiting.
        drop(span);

        let done = progress.wait_for(Option::is_some);
        let done = timeout(self.limits.variant_wait, done).instrument(wait);
        let done = done.await.map_err(|_| Error::busy("limits.variant_wait"))?;
        // Stopped by `shutdown`.
        let result = done.ok().and_then(|done| done.clone());
        result.unwrap_or(Err(Error::Busy))
    }

    /// Makes a variant for which nobody waits. If the line is full, it is made
    /// at the first request.
    pub fn generate_later(self: &Arc<Self>, generation: Generation) {
        let _ = self.join_or_start(generation);
    }

    fn join_or_start(self: &Arc<Self>, generation: Generation) -> Result<Task> {
        let key = (generation.object.clone(), generation.candidate.file.clone());
        // Held until the entry is there, so that nobody starts a second task,
        // and a task that is already done waits before it removes the entry.
        let mut running = self.running.lock();
        if let Some(task) = running.get(&key) {
            return Ok(task.clone());
        }

        let permit = self.line.places.clone().try_acquire_owned();
        let place = Place {
            _permit: permit.map_err(|_| Error::busy("limits.max_waiting_variants"))?,
            _counted: Counted::new(|change| metric!(counter.moxyd.variant.waiting = change)),
        };
        let (sender, progress) = watch::channel(None);
        let span = info_span!(
            "make variant",
            object = %generation.object,
            file = generation.candidate.file,
            result = Empty,
            otel.status_code = Empty,
        );
        let inner = self.clone();
        let entry_key = key.clone();
        let work = async move {
            let entry = Entry {
                inner: inner.clone(),
                key: entry_key,
            };
            inner.run(generation, entry, sender, place).await;
        };
        self.tasks.spawn(work.instrument(span.clone()))?;
        let task = Task { progress, span };
        running.insert(key, task.clone());
        Ok(task)
    }

    async fn run(
        &self,
        generation: Generation,
        entry: Entry,
        sender: watch::Sender<Progress>,
        place: Place,
    ) {
        let begin = Instant::now();
        let result = self.make(&generation, place).await;
        report(&generation, &result, begin.elapsed());
        let image = match result {
            Ok(Outcome::Image(image)) => image,
            // Not remembered: the next request tries again.
            other => {
                drop(entry);
                sender.send_replace(Some(other));
                return;
            }
        };
        sender.send_replace(Some(Ok(Outcome::Image(image.clone()))));
        // Encrypting does not pause, and whoever was woken can be on this thread.
        yield_now().await;

        // Nobody waits for the write, and its error is already logged. The entry
        // stays until it ends, otherwise a request in between would start again.
        let key = key(
            &generation.object,
            Part::Variant(generation.candidate.file.clone()),
        );
        let body = stream::iter(image.chunks.into_iter().map(Ok::<_, BoxError>));
        let write = self.store.write(&key, body);
        let _ = self.store.in_time(&key, image.size, write).await;
        drop(entry);
    }

    async fn make(&self, generation: &Generation, place: Place) -> Result<Outcome> {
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
                self.store
                    .in_time(&key(object, Part::Meta), 0, load)
                    .await?
            }
        };
        let source = meta.image().ok_or_else(|| self.not_an_image(object))?;
        let candidates = choices.for_image(&source, &self.processor);
        if !candidates.contains(candidate) {
            return Ok(Outcome::Unfit(meta));
        }

        // The limit can be lower than at the upload. Then the original would be read
        // at every request, only to be refused.
        if source.pixels() > max_pixels.get(source.format) {
            return Err(Error::TooLarge);
        }

        // Once more: the answer that led here can be older than the end of another
        // generation. Then all of this work would be repeated.
        let key = key(object, Part::Variant(candidate.file.clone()));
        let stored = self.store.in_time(&key, 0, self.store.read(&key, ..)).await;
        match stored {
            Ok(_) => return Ok(Outcome::Stored),
            Err(Error::NotFound) => {}
            Err(err) => return Err(err),
        }

        let mut place = Some(place);
        let mut attempt = 1;
        loop {
            match self.in_turn(generation, &meta, &mut place).await {
                // Nothing is held any more, so it can wait once more.
                Err(moxyd_image::Error::Busy) if attempt < ATTEMPTS => attempt += 1,
                Err(moxyd_image::Error::Busy) => {
                    return Err(Error::busy("image_processing.max_memory"));
                }
                Ok(image) => return image.map(Outcome::Image),
                Err(err) => {
                    let file = Some(candidate.file.as_str());
                    return Err(self.store.image_failed(object, file, err));
                }
            }
        }
    }

    /// Waits until no other tiles are cut and no other very large original is
    /// read, if this is one. Then for a turn, for a place in the image queue, and
    /// for the memory of the whole original, always in this order. The outer error
    /// is one of `moxyd_image`.
    async fn in_turn(
        &self,
        generation: &Generation,
        meta: &Meta,
        place: &mut Option<Place>,
    ) -> moxyd_image::Result<Result<Encoded>> {
        let begin = Instant::now();
        let has_tiles = generation.candidate.output.tiles.is_some();
        let is_large = self.source_memory.is_large(meta.size);
        let line = &self.line;
        let permits = async {
            let tiles = permit(&line.tiles, has_tiles, || {
                info_span!("wait for other tiles")
            });
            let tiles = tiles.await?;
            let large = permit(&line.large, is_large, || {
                info_span!("wait for another large original")
            });
            let large = large.await?;
            let turn = permit(&line.turns, true, || info_span!("wait for a turn"));
            Ok((tiles, large, turn.await?))
        };
        let (_tiles, large, _turn) = match permits.await {
            Ok(permits) => permits,
            Err(err) => return Ok(Err(err)),
        };
        // Does not wait in the line any more.
        place.take();
        metric!(histogram.moxyd.variant.wait_ms = millis(begin.elapsed()));

        let queue = self.processor.place();
        let queue = queue.instrument(info_span!("wait for a place")).await?;
        let source = match self.load_source(&generation.object, meta.size).await {
            Ok(source) => source,
            Err(err) => return Ok(Err(err)),
        };
        let job = Job {
            outputs: vec![generation.candidate.output.clone()],
            // Already checked, with the limit of its format.
            max_pixels: u64::MAX,
        };
        let input = stream::iter([Ok(source)]);
        let mut processed = self.processor.process_at(queue, input, job).await?;
        // It is decoded, and its memory is free again.
        drop(large);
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
        let buffer = self.source_memory.wait_for_buffer(size);
        let mut buffer = buffer
            .instrument(info_span!("wait for memory of the original"))
            .await?;
        let key = key(object, Part::Orig);
        let read = async {
            let mut file = self.store.read(&key, ..).await?;
            while let Some(bytes) = file.body.try_next().await? {
                buffer.push(&bytes)?;
            }
            Ok(buffer.finish())
        };
        self.store.in_time(&key, size, read).await
    }
}

/// The end of every generation: in the log, in its span and in the metrics.
fn report(generation: &Generation, result: &Result<Outcome>, duration: Duration) {
    let Generation {
        object,
        candidate,
        choices,
        ..
    } = generation;
    let (file, duration_ms) = (candidate.file.as_str(), millis(duration));
    let name = match result {
        Ok(Outcome::Image(image)) => {
            debug!(%object, file, size = image.size, duration_ms, "made a variant");
            "made"
        }
        Ok(Outcome::Unfit(_)) => "unfit",
        Ok(Outcome::Stored) => "stored",
        Err(Error::NotFound) => "not_found",
        Err(Error::Busy) => "busy",
        // Already logged.
        Err(err) if err.is_logged() => "failed",
        Err(err) => {
            debug!(%object, file, "a variant cannot be made: {err}");
            "refused"
        }
    };

    let span = Span::current();
    span.record("result", name);
    if name == "failed" {
        span.record("otel.status_code", "ERROR");
    }
    metric!(
        histogram.moxyd.variant.duration_ms = duration_ms,
        bucket = object.bucket,
        variant = choices.name,
        result = name,
    );
}
