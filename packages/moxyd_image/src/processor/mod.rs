pub mod pipeline;
mod worker;

use std::{
    borrow::Cow,
    fmt, io,
    panic::{AssertUnwindSafe, catch_unwind},
    pin::pin,
    sync::Arc,
};

use bytes::Bytes;
use futures::{
    Stream, StreamExt,
    stream::{self, BoxStream},
};
use tokio::{
    sync::{OwnedSemaphorePermit, Semaphore, mpsc, oneshot},
    time::timeout,
};

pub use self::pipeline::{fingerprint, plan};
use self::{
    pipeline::{FIXED_MEMORY, Pipeline, estimate, estimate_decoded},
    worker::Workers,
};
use crate::{
    config::{Limits, TransformConfig},
    error::{BoxError, Error, Result},
    formats::{Decoder, Header, ImageInfo, Inspected, OutputFormat, inspect},
    image::{Image, Shape},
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
}

pub struct Processed {
    pub source: ImageInfo,
    /// Yields each result as soon as it is ready, not in the order of
    /// `outputs`. An error belongs to one output, the others still follow.
    pub images: BoxStream<'static, Result<ProcessedImage>>,
}

pub struct ProcessedImage {
    /// Position in `outputs`.
    pub index: usize,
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
    /// Gate 3, one permit per thread. Whoever has one finds a free thread.
    jobs: Arc<Semaphore>,
    workers: Workers,
}

/// Permits are counted in `u32`, so bytes would end at 4 GiB.
const MEMORY_UNIT: u64 = 1024;

/// Go with the work and are released when it really ends.
struct Permits {
    _queue: OwnedSemaphorePermit,
    memory: OwnedSemaphorePermit,
    _job: OwnedSemaphorePermit,
}

impl Permits {
    /// Returns all memory above `needed` bytes, so that the next job can start.
    fn shrink_memory(&mut self, needed: u64) {
        let needed = usize::try_from(needed.div_ceil(MEMORY_UNIT)).unwrap_or(usize::MAX);
        let unused = self.memory.num_permits().saturating_sub(needed);
        drop(self.memory.split(unused));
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
        let pipelines = job
            .outputs
            .iter()
            .map(Pipeline::new)
            .collect::<Result<Vec<_>>>()?;
        if pipelines.is_empty() {
            return Err(Error::config("a job needs at least one output"));
        }

        let queue = self
            .inner
            .queue
            .clone()
            .try_acquire_owned()
            .map_err(|_| Error::Busy)?;
        let data = timeout(self.inner.limits.queue_timeout, read(input))
            .await
            .map_err(|_| {
                let reason = "the input was not complete in time";
                Error::Input(io::Error::new(io::ErrorKind::TimedOut, reason).into())
            })??;

        let source = inspect(&data)?;
        self.start(queue, data, source, pipelines, job.max_pixels)
            .await
    }

    /// Everything after the source is read and recognised.
    async fn start(
        &self,
        queue: OwnedSemaphorePermit,
        data: Bytes,
        source: Inspected,
        pipelines: Vec<Pipeline>,
        max_pixels: u64,
    ) -> Result<Processed> {
        let Inspected {
            decoder,
            header,
            info,
        } = source;
        let memory = self.check(&header, &info, &pipelines, max_pixels)?;
        let permits = self.inner.admit(queue, memory).await?;

        let (decoded, wait_decoded) = oneshot::channel();
        let (results, mut images) = mpsc::unbounded_channel();
        let work = Work {
            data,
            decoder,
            pipelines,
            results,
        };
        self.inner.workers.send(move || {
            let mut permits = permits;
            work.run(decoded, |needed| permits.shrink_memory(needed));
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

    /// Everything that can be refused before decoding. Returns the estimate.
    fn check(
        &self,
        header: &Header,
        source: &ImageInfo,
        pipelines: &[Pipeline],
        max_pixels: u64,
    ) -> Result<u64> {
        let pixels = header.shape.pixels();
        if pixels > max_pixels {
            return Err(Error::TooLarge(format!(
                "{pixels} pixels, the limit is {max_pixels}"
            )));
        }

        let shape = Shape::new(source.width, source.height, header.shape.alpha);
        for pipeline in pipelines {
            pipeline.plan(shape)?;
        }

        let memory = estimate(header, pipelines);
        let limit = self.inner.limits.job_memory();
        if memory.div_ceil(MEMORY_UNIT) > limit / MEMORY_UNIT {
            return Err(Error::TooLarge(format!(
                "about {} MiB of memory needed, `max_job_memory` is {} MiB",
                memory >> 20,
                limit >> 20
            )));
        }
        Ok(memory)
    }
}

impl Inner {
    /// Gates 2 and 3, always in this order: who holds memory waits only for a
    /// thread, and those always become free.
    async fn admit(&self, queue: OwnedSemaphorePermit, memory: u64) -> Result<Permits> {
        let units = u32::try_from(memory.div_ceil(MEMORY_UNIT))
            .map_err(|_| Error::TooLarge("estimate out of range".into()))?;

        let wait = async {
            // The semaphores are never closed.
            let memory = self.memory.clone().acquire_many_owned(units).await.ok()?;
            let job = self.jobs.clone().acquire_owned().await.ok()?;
            Some(Permits {
                _queue: queue,
                memory,
                _job: job,
            })
        };
        timeout(self.limits.queue_timeout, wait)
            .await
            .ok()
            .flatten()
            .ok_or(Error::Busy)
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
    pipelines: Vec<Pipeline>,
    /// Closed when the caller is gone.
    results: mpsc::UnboundedSender<Result<ProcessedImage>>,
}

impl Work {
    /// `shrink_memory` is told how much memory is still needed after decoding.
    fn run(self, decoded: oneshot::Sender<Result<()>>, shrink_memory: impl FnOnce(u64)) {
        let Self {
            data,
            decoder,
            pipelines,
            results,
        } = self;
        if results.is_closed() {
            return;
        }

        let source = guard(|| prepare(decoder, &data));
        drop(data);
        let source = match source {
            Ok(source) => source,
            Err(err) => {
                let _ = decoded.send(Err(err));
                return;
            }
        };
        shrink_memory(estimate_decoded(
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
        for index in order {
            if results.is_closed() {
                return;
            }
            let pipeline = &pipelines[index];

            if !matches!(&current, Some((shared, _)) if keys[*shared] == keys[index]) {
                // Freed before the next one is made.
                drop(current.take());
                match guard(|| pipeline.transform(&source, || results.is_closed())) {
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

            let result = guard(|| pipeline.encode(image)).map(|bytes| {
                let (width, height) = image.shape().size();
                ProcessedImage {
                    index,
                    width,
                    height,
                    size: bytes.len() as u64,
                    body: stream::iter([Ok(Bytes::from(bytes))]).boxed(),
                }
            });
            let _ = results.send(result);
        }
    }
}

/// The steps that all outputs share.
fn prepare(decoder: &dyn Decoder, data: &[u8]) -> Result<Image> {
    let decoded = decoder.decode(data)?;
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
