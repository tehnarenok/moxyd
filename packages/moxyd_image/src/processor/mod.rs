pub mod pipeline;
mod threads;
mod worker;

use std::{
    borrow::Cow,
    fmt, io,
    panic::{AssertUnwindSafe, catch_unwind},
    pin::pin,
    sync::Arc,
    time::Instant,
};

use bytes::Bytes;
use futures::{
    Stream, StreamExt,
    stream::{self, BoxStream},
};
use moxyd_types::{
    metric,
    metrics::{Counted, millis},
};
use tokio::{
    sync::{OwnedSemaphorePermit, Semaphore, mpsc, oneshot},
    time::timeout,
};
use tracing::{Instrument, Span, debug, field::Empty, info_span};

pub use self::pipeline::{fingerprint, plan};
use self::{
    pipeline::{FIXED_MEMORY, Pipeline, estimate, estimate_decoded, estimate_source, shape},
    threads::Threads,
    worker::Workers,
};
use crate::{
    config::{Limits, TransformConfig},
    error::{BoxError, Error, Result},
    formats::{Decoder, ImageInfo, Inspected, OutputFormat, inspect},
    image::Image,
    transform::{Orient, ToSrgb, Transform},
};

pub struct Job {
    pub outputs: Vec<Output>,
    /// Limit of the bucket.
    pub max_pixels: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Output {
    pub transform: TransformConfig,
    pub format: OutputFormat,
    /// Resolved by the caller. The default of the format when absent; PNG must
    /// not have one.
    pub quality: Option<u8>,
    /// Side of a tile. The result is then one file with all tiles of the image,
    /// see [`TileIndex`](crate::TileIndex), and `format` is the one of a tile.
    pub tiles: Option<u32>,
}

pub struct Processed {
    pub source: ImageInfo,
    /// Yields each result as soon as it is ready, not in the order of
    /// `outputs`. An error belongs to one output, the others still follow. This
    /// includes `TooLarge` for an output that does not fit.
    ///
    /// Results count towards `max_memory` until the last copy of their bytes is
    /// dropped. Write them with a timeout, and do not start another image while
    /// holding them, otherwise it can fail with `Busy`.
    pub images: BoxStream<'static, Result<ProcessedImage>>,
}

pub struct ProcessedImage {
    /// Position in `outputs`.
    pub index: usize,
    /// With tiles, the size of the largest level.
    pub width: u32,
    pub height: u32,
    pub size: u64,
    pub body: BoxStream<'static, Result<Bytes>>,
}

impl fmt::Debug for Processed {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Processed")
            .field("source", &self.source)
            .finish_non_exhaustive()
    }
}

impl fmt::Debug for ProcessedImage {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ProcessedImage")
            .field("index", &self.index)
            .field("width", &self.width)
            .field("height", &self.height)
            .field("size", &self.size)
            .finish_non_exhaustive()
    }
}

/// Owns the queue and the threads. Cheap to clone, all clones share them.
///
/// Create it once per process, otherwise the limits do not hold.
#[derive(Clone)]
pub struct ImageProcessor {
    inner: Arc<Inner>,
}

struct Inner {
    limits: Limits,
    /// Gate 1, one permit per image.
    queue: Arc<Semaphore>,
    /// Gate 2, one permit per `MEMORY_UNIT`. Tokio's semaphore is fair, so a
    /// large image is not overtaken forever.
    memory: Arc<Semaphore>,
    /// Gate 3, one permit per thread. Whoever has one finds a free thread. A job
    /// can borrow more of them, see `Threads`.
    jobs: Arc<Semaphore>,
    workers: Workers,
}

/// One of the `max_queue` places for an image. See [`ImageProcessor::place`].
#[derive(Debug)]
pub struct Place {
    _permit: OwnedSemaphorePermit,
    _counted: Counted,
}

impl Place {
    fn new(permit: OwnedSemaphorePermit) -> Self {
        Self {
            _permit: permit,
            _counted: Counted::new(|change| metric!(counter.moxyd.image.queued = change)),
        }
    }
}

/// Permits are counted in `u32`, so bytes would end at 4 GiB.
const MEMORY_UNIT: u64 = 1024;

/// Go with the work and are released when it really ends.
struct Permits {
    _place: Place,
    memory: OwnedSemaphorePermit,
    _job: OwnedSemaphorePermit,
}

/// The memory of one job. A trait only for tests.
trait Budget {
    /// Returns all memory above `needed` bytes, so that the next job can start.
    fn shrink_memory(&mut self, needed: u64);

    /// Gives a result its own part of the memory, which is returned when the
    /// last piece of it is dropped, however long that takes. `rest` is
    /// what the job itself still uses.
    ///
    /// A result can be larger than estimated. It then gets more memory if some
    /// is free, and fails with `Busy` if not: waiting for it could block forever.
    fn attach(&mut self, pieces: Vec<Vec<u8>>, rest: u64) -> Result<Vec<Bytes>>;
}

impl Budget for Permits {
    fn shrink_memory(&mut self, needed: u64) {
        let unused = self.memory.num_permits().saturating_sub(units(needed));
        drop(self.memory.split(unused));
    }

    fn attach(&mut self, pieces: Vec<Vec<u8>>, rest: u64) -> Result<Vec<Bytes>> {
        let own = units(pieces.iter().map(|piece| piece.capacity() as u64).sum());
        let missing = own
            .saturating_add(units(rest))
            .saturating_sub(self.memory.num_permits());
        if missing > 0 {
            let missing = u32::try_from(missing).map_err(|_| Error::Busy)?;
            let semaphore = self.memory.semaphore().clone();
            let more = semaphore.try_acquire_many_owned(missing);
            self.memory.merge(more.map_err(|_| Error::Busy)?);
        }
        let memory = Arc::new(self.memory.split(own));
        let hold = |bytes| {
            Bytes::from_owner(Held {
                bytes,
                _memory: memory.clone(),
            })
        };
        Ok(pieces.into_iter().map(hold).collect())
    }
}

/// Permits for this many bytes.
fn units(bytes: u64) -> usize {
    usize::try_from(bytes.div_ceil(MEMORY_UNIT)).unwrap_or(usize::MAX)
}

/// A piece of a result together with the memory permit of the whole. Fields are
/// dropped in this order, so the permit is never released before the memory.
struct Held {
    bytes: Vec<u8>,
    _memory: Arc<Option<OwnedSemaphorePermit>>,
}

impl AsRef<[u8]> for Held {
    fn as_ref(&self) -> &[u8] {
        &self.bytes
    }
}

impl ImageProcessor {
    /// Starts the threads.
    pub fn new(limits: Limits) -> Result<Self> {
        let count = |name: &str, value: usize| match value {
            1..=Semaphore::MAX_PERMITS => Ok(value),
            _ => Err(Error::config(format!("`{name}` must not be {value}"))),
        };
        let max_jobs = count("max_jobs", limits.max_jobs)?;
        let max_queue = count("max_queue", limits.max_queue)?;
        let units = u32::try_from(limits.max_memory / MEMORY_UNIT)
            .ok()
            .and_then(|units| usize::try_from(units).ok())
            .filter(|units| *units <= Semaphore::MAX_PERMITS)
            .ok_or_else(|| Error::config("`max_memory` is too large"))?;
        if limits.job_memory() > limits.max_memory {
            return Err(Error::config(
                "`max_job_memory` must not be above `max_memory`",
            ));
        }
        count("max_job_threads", limits.job_threads())?;
        if limits.job_threads() > max_jobs {
            return Err(Error::config(
                "`max_job_threads` must not be above `max_jobs`",
            ));
        }
        if limits.job_memory() <= FIXED_MEMORY {
            return Err(Error::config(match limits.max_job_memory {
                Some(_) => "`max_job_memory` is too small for any image",
                None => "`max_memory` is too small, one image gets half of it",
            }));
        }

        let workers = Workers::start(max_jobs)
            .map_err(|err| Error::config(format!("cannot start {max_jobs} threads: {err}")))?;

        Ok(Self {
            inner: Arc::new(Inner {
                queue: Arc::new(Semaphore::new(max_queue)),
                memory: Arc::new(Semaphore::new(units)),
                jobs: Arc::new(Semaphore::new(max_jobs)),
                workers,
                limits,
            }),
        })
    }

    /// Whether `process` can make this output in a job of its own: the format can
    /// hold its size, and it stays within `max_job_memory`. Decodes nothing and
    /// never waits.
    pub fn fits(&self, source: &ImageInfo, output: &Output) -> bool {
        self.check_source(source).is_ok()
            && Pipeline::new(output)
                .and_then(|pipeline| self.check_output(source, &pipeline))
                .is_ok()
    }

    /// Queues the image and resolves once the source is checked and decoded.
    ///
    /// The job holds its place in the queue while it reads `input`, so pass data
    /// that is already complete, best in one piece, and never the body of a
    /// client request. Reading fails with `Input` after `queue_timeout`.
    ///
    /// Dropping the future or the result stops the work before its next step.
    pub async fn process<S>(&self, input: S, job: Job) -> Result<Processed>
    where
        S: Stream<Item = Result<Bytes, BoxError>> + Send,
    {
        let queue = self.inner.queue.clone();
        self.process_when(
            || queue.try_acquire_owned().ok().map(Place::new),
            input,
            job,
        )
        .await
    }

    /// Waits for a place in the queue, first come, first served, and as long as
    /// it takes. For callers that hold nothing yet that others need: whoever
    /// calls `process` does not wait and gets `Busy`.
    pub async fn place(&self) -> Result<Place> {
        let queue = self.inner.queue.clone();
        // The semaphore is never closed.
        let place = queue.acquire_owned().await;
        place.map(Place::new).map_err(|_| Error::Busy)
    }

    /// Like [`process`](Self::process), with a place from [`place`](Self::place).
    pub async fn process_at<S>(&self, place: Place, input: S, job: Job) -> Result<Processed>
    where
        S: Stream<Item = Result<Bytes, BoxError>> + Send,
    {
        self.process_when(|| Some(place), input, job).await
    }

    /// With a span for the whole job. It ends when the last output is made.
    async fn process_when<S>(
        &self,
        place: impl FnOnce() -> Option<Place>,
        input: S,
        job: Job,
    ) -> Result<Processed>
    where
        S: Stream<Item = Result<Bytes, BoxError>> + Send,
    {
        let span = info_span!(
            "process image",
            // Signed, because the export writes unsigned numbers as text.
            outputs = job.outputs.len() as i64,
            source.format = Empty,
            source.width = Empty,
            source.height = Empty,
            memory_mib = Empty,
            result = Empty,
        );
        let processed = self.process_in_span(place, input, job);
        let processed = processed.instrument(span.clone()).await;

        let result = match &processed {
            Ok(_) => "ok",
            Err(err) => err.outcome(),
        };
        span.record("result", result);
        metric!(monotonic_counter.moxyd.image.jobs = 1_u64, result);
        processed
    }

    async fn process_in_span<S>(
        &self,
        place: impl FnOnce() -> Option<Place>,
        input: S,
        job: Job,
    ) -> Result<Processed>
    where
        S: Stream<Item = Result<Bytes, BoxError>> + Send,
    {
        let pipelines = job
            .outputs
            .iter()
            .map(Pipeline::new)
            .collect::<Result<Vec<_>>>()?;
        if pipelines.is_empty() {
            return Err(Error::config("a job needs at least one output"));
        }

        let place = place().ok_or(Error::Busy)?;
        let data = timeout(self.inner.limits.queue_timeout, read(input))
            .await
            .map_err(|_| {
                let reason = "the input was not complete in time";
                Error::Input(io::Error::new(io::ErrorKind::TimedOut, reason).into())
            })??;

        let source = inspect(&data)?;
        self.start(place, data, source, pipelines, job.max_pixels)
            .await
    }

    /// Everything after the source is read and recognised.
    async fn start(
        &self,
        place: Place,
        data: Bytes,
        source: Inspected,
        pipelines: Vec<Pipeline>,
        max_pixels: u64,
    ) -> Result<Processed> {
        let Inspected { decoder, info } = source;
        let span = Span::current();
        span.record("source.format", info.format.name());
        span.record("source.width", i64::from(info.width));
        span.record("source.height", i64::from(info.height));
        let Checked {
            indices,
            pipelines,
            refused,
        } = self.check(&info, pipelines, max_pixels)?;
        let memory = estimate(&info, &pipelines);
        span.record("memory_mib", (memory >> 20) as i64);
        let permits = self.inner.admit(place, memory).await?;

        let (decoded, wait_decoded) = oneshot::channel();
        let (results, mut images) = mpsc::unbounded_channel();
        for err in refused {
            debug!(
                error = &err as &dyn std::error::Error,
                "an output is left out"
            );
            let _ = results.send(Err(err));
        }
        let work = Work {
            data,
            decoder,
            indices,
            pipelines,
            results,
            threads: Threads {
                limit: self.inner.limits.job_threads(),
                jobs: self.inner.jobs.clone(),
                memory: self.inner.memory.clone(),
            },
        };
        self.inner.workers.send(move || {
            let mut permits = permits;
            let _running = Counted::new(|change| metric!(counter.moxyd.image.running = change));
            // Otherwise the steps on this thread would not belong to the job.
            span.in_scope(|| work.run(decoded, &mut permits));
        });

        // Only a panic outside of the codecs drops the sender.
        wait_decoded
            .await
            .unwrap_or_else(|_| Err(Error::invalid("image task failed")))?;

        Ok(Processed {
            source: info,
            images: stream::poll_fn(move |cx| images.poll_recv(cx)).boxed(),
        })
    }

    /// Everything that can be refused before decoding. Fails if nothing is left
    /// to do.
    fn check(
        &self,
        source: &ImageInfo,
        pipelines: Vec<Pipeline>,
        max_pixels: u64,
    ) -> Result<Checked> {
        let pixels = source.pixels();
        if pixels > max_pixels {
            return Err(Error::TooLarge(format!(
                "{pixels} pixels, the limit is {max_pixels}"
            )));
        }
        self.check_source(source)?;

        let mut checked = Checked::default();
        for (index, pipeline) in pipelines.into_iter().enumerate() {
            match self.check_output(source, &pipeline) {
                Ok(()) => {
                    checked.indices.push(index);
                    checked.pipelines.push(pipeline);
                }
                Err(err) => checked.refused.push(err),
            }
        }

        // Each of them fits alone, but all results stay in memory. Without the
        // heaviest ones, as many as possible are made.
        while let Err(err) = self.check_memory(estimate(source, &checked.pipelines)) {
            // Without decoding, which can need more than any output and would then
            // make all of them equal.
            let shape = shape(source);
            let alone = checked
                .pipelines
                .iter()
                .map(|pipeline| estimate_decoded(shape.bytes(), shape, [pipeline]));
            let Some((heaviest, _)) = alone.enumerate().max_by_key(|(_, memory)| *memory) else {
                return Err(err);
            };
            checked.indices.remove(heaviest);
            checked.pipelines.remove(heaviest);
            checked.refused.push(err);
        }

        match checked.pipelines.is_empty() {
            true => Err(checked.refused.swap_remove(0)),
            false => Ok(checked),
        }
    }

    /// Whether the source can be decoded.
    fn check_source(&self, source: &ImageInfo) -> Result<()> {
        self.check_memory(estimate_source(source))
    }

    /// Whether this output can be made if there is no other.
    fn check_output(&self, source: &ImageInfo, pipeline: &Pipeline) -> Result<()> {
        pipeline.plan(shape(source))?;
        self.check_memory(estimate(source, [pipeline]))
    }

    fn check_memory(&self, memory: u64) -> Result<()> {
        let limit = self.inner.limits.job_memory();
        if memory.div_ceil(MEMORY_UNIT) > limit / MEMORY_UNIT {
            return Err(Error::TooLarge(format!(
                "about {} MiB of memory needed, `max_job_memory` is {} MiB",
                memory >> 20,
                limit >> 20
            )));
        }
        Ok(())
    }
}

/// The outputs of a job, sorted out before decoding.
#[derive(Default)]
struct Checked {
    /// Position of every pipeline in `Job::outputs`.
    indices: Vec<usize>,
    pipelines: Vec<Pipeline>,
    /// One error for every output that is left out.
    refused: Vec<Error>,
}

impl Inner {
    /// Gates 2 and 3, always in this order: who holds memory waits only for a
    /// thread, and those always become free.
    async fn admit(&self, place: Place, memory: u64) -> Result<Permits> {
        let units = u32::try_from(memory.div_ceil(MEMORY_UNIT))
            .map_err(|_| Error::TooLarge("estimate out of range".into()))?;

        let wait = async {
            // The semaphores are never closed.
            let memory = self.memory.clone().acquire_many_owned(units);
            let memory = memory
                .instrument(info_span!("wait for memory"))
                .await
                .ok()?;
            let job = self.jobs.clone().acquire_owned();
            let job = job.instrument(info_span!("wait for a thread")).await.ok()?;
            Some(Permits {
                _place: place,
                memory,
                _job: job,
            })
        };
        let begin = Instant::now();
        let permits = timeout(self.limits.queue_timeout, wait)
            .await
            .ok()
            .flatten();
        metric!(histogram.moxyd.image.wait_ms = millis(begin.elapsed()));
        permits.ok_or(Error::Busy)
    }
}

impl fmt::Debug for ImageProcessor {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ImageProcessor")
            .field("limits", &self.inner.limits)
            .finish_non_exhaustive()
    }
}

async fn read(input: impl Stream<Item = Result<Bytes, BoxError>> + Send) -> Result<Bytes> {
    let mut input = pin!(input);
    let mut chunks = Vec::new();
    while let Some(chunk) = input.next().await {
        chunks.push(chunk.map_err(Error::Input)?);
    }
    Ok(match chunks.len() {
        1 => chunks.remove(0),
        _ => {
            // Every chunk is freed as soon as it is copied, and the system
            // provides the pages of the buffer only when they are written. So
            // the input does not take its size twice.
            let mut data = Vec::with_capacity(chunks.iter().map(Bytes::len).sum());
            for chunk in chunks {
                data.extend_from_slice(&chunk);
            }
            data.into()
        }
    })
}

/// Runs on an image thread.
struct Work {
    data: Bytes,
    decoder: &'static dyn Decoder,
    /// Position of every pipeline in `Job::outputs`.
    indices: Vec<usize>,
    pipelines: Vec<Pipeline>,
    /// Closed when the caller is gone.
    results: mpsc::UnboundedSender<Result<ProcessedImage>>,
    threads: Threads,
}

impl Work {
    fn run(self, decoded: oneshot::Sender<Result<()>>, permits: &mut impl Budget) {
        let Self {
            data,
            decoder,
            indices,
            pipelines,
            results,
            threads,
        } = self;
        if results.is_closed() {
            return;
        }

        let format = decoder.format().name();
        let begin = Instant::now();
        let source = info_span!("decode", format, threads = Empty)
            .in_scope(|| guard(|| prepare(decoder, &data, &threads)));
        let duration_ms = millis(begin.elapsed());
        debug!(format, duration_ms, "decoded an image");
        metric!(histogram.moxyd.image.decode_ms = duration_ms, format);
        drop(data);
        let source = match source {
            Ok(source) => source,
            Err(err) => {
                let _ = decoded.send(Err(err));
                return;
            }
        };
        permits.shrink_memory(estimate_decoded(
            source.memory(),
            source.shape(),
            &pipelines,
        ));
        let _ = decoded.send(Ok(()));

        // Outputs that differ only in format or quality follow each other and
        // use the same picture.
        let keys: Vec<_> = pipelines.iter().map(Pipeline::shared_key).collect();
        let first = |index: usize| keys.iter().position(|key| *key == keys[index]);
        let mut order: Vec<usize> = (0..pipelines.len()).collect();
        order.sort_by_key(|&index| first(index));

        let mut current: Option<(usize, Cow<Image>)> = None;
        for (done, &index) in order.iter().enumerate() {
            if results.is_closed() {
                return;
            }
            let pipeline = &pipelines[index];

            if !matches!(&current, Some((shared, _)) if keys[*shared] == keys[index]) {
                // Freed before the next one is made.
                drop(current.take());
                let begin = Instant::now();
                let image = info_span!("transform")
                    .in_scope(|| guard(|| pipeline.transform(&source, || results.is_closed())));
                metric!(histogram.moxyd.image.transform_ms = millis(begin.elapsed()));
                match image {
                    Ok(Some(image)) => current = Some((index, image)),
                    Ok(None) => return,
                    Err(err) => {
                        let _ = results.send(Err(err));
                        continue;
                    }
                }
                if results.is_closed() {
                    return;
                }
            }
            let Some((_, image)) = &current else {
                continue;
            };

            let result = encode(pipeline, image, &threads).and_then(|mut pieces| {
                pieces.iter_mut().for_each(Vec::shrink_to_fit);
                let size = pieces.iter().map(|piece| piece.len() as u64).sum();
                let (width, height) = image.shape().size();

                // The pictures are still there, and other outputs may follow.
                let shared = match image {
                    Cow::Owned(image) => image.memory(),
                    Cow::Borrowed(_) => 0,
                };
                let live = source.memory() + shared;
                let next = order[done + 1..].iter().map(|&index| &pipelines[index]);
                let rest = match next.len() {
                    0 => live,
                    _ => live.max(estimate_decoded(source.memory(), source.shape(), next)),
                };

                Ok(ProcessedImage {
                    index: indices[index],
                    width,
                    height,
                    size,
                    body: stream::iter(permits.attach(pieces, rest)?.into_iter().map(Ok)).boxed(),
                })
            });
            let _ = results.send(result);
        }
    }
}

/// With a span and a metric.
fn encode(pipeline: &Pipeline, image: &Image, threads: &Threads) -> Result<Vec<Vec<u8>>> {
    let format = pipeline.format().name();
    let (width, height) = image.shape().size();
    let span = info_span!(
        "encode",
        format,
        width = i64::from(width),
        height = i64::from(height),
        tiles = pipeline
            .tiles(image.shape())
            .map(|tiles| tiles.count() as i64),
        threads = Empty,
        size = Empty,
    )
    .entered();
    let begin = Instant::now();
    let result = guard(|| {
        let threads = threads.borrow(pipeline.parallel(image));
        pipeline.encode(image, threads.count())
    });

    let duration_ms = millis(begin.elapsed());
    let size = result.as_ref().ok();
    let size = size.map(|pieces| pieces.iter().map(Vec::len).sum::<usize>() as i64);
    span.record("size", size);
    debug!(format, width, height, size, duration_ms, "encoded an image");
    metric!(histogram.moxyd.image.encode_ms = duration_ms, format);
    result
}

/// The steps that all outputs share.
fn prepare(decoder: &dyn Decoder, data: &[u8], threads: &Threads) -> Result<Image> {
    let decoded = {
        let threads = threads.borrow(decoder.parallel(data)?);
        decoder.decode(data, threads.count())?
    };
    let image = Orient(decoded.orientation).apply(Cow::Owned(decoded.image))?;
    let mut image = ToSrgb(decoded.profile).apply(image)?.into_owned();
    // Many files have an alpha channel that they do not use. Encoding it would
    // take much more time and memory.
    image.drop_unused_alpha();
    Ok(image)
}

/// Turns a panic of a codec into an error.
pub fn guard<T>(work: impl FnOnce() -> Result<T>) -> Result<T> {
    catch_unwind(AssertUnwindSafe(work)).unwrap_or_else(|panic| {
        let message = panic
            .downcast_ref::<&str>()
            .copied()
            .or_else(|| panic.downcast_ref::<String>().map(String::as_str))
            .unwrap_or("unknown reason");
        Err(Error::invalid(format!("the codec panicked: {message}")))
    })
}

#[cfg(test)]
mod tests;
