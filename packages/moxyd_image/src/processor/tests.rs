//! The gates and the threads, with decoders that block or panic.

use std::{
    sync::{Mutex, mpsc as std_mpsc},
    thread,
    time::Duration,
};

use tokio::time::Instant;

use super::*;
use crate::{
    formats::{Decoded, Header, Parallel, SourceFormat},
    image::{Orientation, Shape},
};

const TIMEOUT: Duration = Duration::from_secs(30);

fn processor(max_jobs: usize, max_memory: u64, max_queue: usize) -> ImageProcessor {
    ImageProcessor::new(Limits {
        max_jobs,
        max_job_threads: None,
        max_memory,
        max_job_memory: None,
        max_queue,
        queue_timeout: TIMEOUT,
    })
    .unwrap()
}

fn output(format: OutputFormat, width: Option<u32>) -> Output {
    Output {
        transform: TransformConfig {
            width,
            ..Default::default()
        },
        format,
        quality: None,
        tiles: None,
    }
}

/// Decodes to 4x4 pixels after running `during`, and says that this takes
/// `memory`.
struct Fake<F> {
    during: F,
    memory: u64,
}

impl<F: Fn() + Send + Sync> Decoder for Fake<F> {
    fn format(&self) -> SourceFormat {
        SourceFormat::Png
    }

    fn matches(&self, _head: &[u8]) -> bool {
        true
    }

    fn header(&self, _data: &[u8]) -> Result<Header> {
        Ok(Header {
            shape: Shape::new(4, 4, false),
            orientation: Orientation::NORMAL,
            memory: self.memory,
        })
    }

    fn decode(&self, _data: &[u8], _threads: usize) -> Result<Decoded> {
        (self.during)();
        Ok(Decoded {
            image: Image::zeroed(Shape::new(4, 4, false)),
            orientation: Orientation::NORMAL,
            profile: None,
        })
    }
}

fn fake(during: impl Fn() + Send + Sync + 'static) -> &'static dyn Decoder {
    fake_with_memory(0, during)
}

fn fake_with_memory(
    memory: u64,
    during: impl Fn() + Send + Sync + 'static,
) -> &'static dyn Decoder {
    Box::leak(Box::new(Fake { during, memory }))
}

/// Like `process`, with a decoder of its own.
async fn process(
    processor: &ImageProcessor,
    decoder: &'static dyn Decoder,
    outputs: &[Output],
) -> Result<Processed> {
    let queue = processor.inner.queue.clone().try_acquire_owned();
    let source = Inspected {
        decoder,
        info: ImageInfo {
            format: decoder.format(),
            width: 4,
            height: 4,
            alpha: false,
            decode_memory: decoder.header(&[])?.decode_memory(),
        },
    };
    let pipelines = outputs.iter().map(Pipeline::new).collect::<Result<_>>()?;
    processor
        .start(
            queue.map(Place::new).map_err(|_| Error::Busy)?,
            Bytes::new(),
            source,
            pipelines,
            100,
        )
        .await
}

/// `count` that are always free.
fn threads(count: usize) -> Threads {
    Threads {
        limit: count,
        jobs: Arc::new(Semaphore::new(count - 1)),
        memory: Arc::new(Semaphore::new(Semaphore::MAX_PERMITS)),
    }
}

/// Remembers what a job needs after decoding.
struct Needed(u64);

impl Budget for Needed {
    fn shrink_memory(&mut self, needed: u64) {
        self.0 = needed;
    }

    fn attach(&mut self, pieces: Vec<Vec<u8>>, _rest: u64) -> Result<Vec<Bytes>> {
        Ok(pieces.into_iter().map(Bytes::from).collect())
    }
}

fn free(processor: &ImageProcessor) -> (usize, usize, usize) {
    let inner = &processor.inner;
    (
        inner.queue.available_permits(),
        inner.memory.available_permits(),
        inner.jobs.available_permits(),
    )
}

/// The last permits are released a moment after the last result.
fn wait_until_free(processor: &ImageProcessor, expected: (usize, usize, usize)) {
    for _ in 0..500 {
        if free(processor) == expected {
            return;
        }
        thread::sleep(Duration::from_millis(10));
    }
    panic!("permits are still held: {:?}", free(processor));
}

#[tokio::test]
async fn image_work_runs_on_its_own_threads() {
    let processor = processor(2, 64 << 20, 4);
    let (sender, names) = std_mpsc::channel();
    let sender = Mutex::new(sender);
    let decoder = fake(move || {
        let name = thread::current().name().unwrap().to_owned();
        sender.lock().unwrap().send(name).unwrap();
    });

    for _ in 0..4 {
        let result = process(&processor, decoder, &[output(OutputFormat::Png, None)]).await;
        let images: Vec<_> = result.unwrap().images.collect().await;
        assert_eq!(images.len(), 1);
        assert!(names.recv().unwrap().starts_with("moxyd-image-"));
    }
    wait_until_free(&processor, (4, 64 << 10, 2));
}

#[tokio::test]
async fn a_panic_fails_one_job_and_releases_its_permits() {
    let processor = processor(1, 64 << 20, 4);
    let before = free(&processor);
    let outputs = [output(OutputFormat::Png, None)];

    let broken = fake(|| panic!("expected in this test"));
    let err = process(&processor, broken, &outputs).await.unwrap_err();
    let Error::InvalidImage(source) = err else {
        panic!("{err:?}");
    };
    assert!(source.to_string().contains("expected in this test"));
    wait_until_free(&processor, before);

    let result = process(&processor, fake(|| ()), &outputs).await.unwrap();
    assert_eq!(result.images.count().await, 1);
    wait_until_free(&processor, before);
}

/// Three jobs for one thread: one runs, one waits, one does not get in.
#[tokio::test(start_paused = true)]
async fn waiting_ends_with_busy() {
    let processor = processor(1, 64 << 20, 2);
    let outputs = [output(OutputFormat::Png, None)];
    let (release, blocked) = std_mpsc::channel::<()>();
    let blocked = Mutex::new(blocked);
    let slow = fake(move || {
        let _ = blocked.lock().unwrap().recv();
    });

    let mut running = Box::pin(process(&processor, slow, &outputs));
    assert!(futures::poll!(&mut running).is_pending());
    assert_eq!(free(&processor).2, 0);

    let start = Instant::now();
    let mut waiting = Box::pin(process(&processor, fake(|| ()), &outputs));
    assert!(futures::poll!(&mut waiting).is_pending());

    let refused = process(&processor, fake(|| ()), &outputs).await;
    assert!(matches!(refused, Err(Error::Busy)));
    assert_eq!(start.elapsed(), Duration::ZERO);

    assert!(matches!(waiting.await, Err(Error::Busy)));
    assert!(start.elapsed() >= TIMEOUT);

    drop(release);
    assert_eq!(running.await.unwrap().images.count().await, 1);
    wait_until_free(&processor, (2, 64 << 10, 1));
}

#[tokio::test(start_paused = true)]
async fn memory_is_given_in_order() {
    let processor = processor(4, 64 << 20, 4);
    let inner = &processor.inner;
    let admit = |memory: u64| {
        let queue = inner.queue.clone().try_acquire_owned().unwrap();
        Box::pin(inner.admit(Place::new(queue), memory))
    };

    let first = admit(40 << 20).await.unwrap();
    let mut large = admit(60 << 20);
    assert!(futures::poll!(&mut large).is_pending());
    // Would fit, but must not overtake.
    let mut small = admit(1 << 20);
    assert!(futures::poll!(&mut small).is_pending());

    drop(first);
    let large = large.await.unwrap();
    let small = small.await.unwrap();
    assert_eq!(free(&processor), (2, (64 - 61) << 10, 2));

    // Giving up while waiting returns everything.
    let mut dropped = admit(60 << 20);
    assert!(futures::poll!(&mut dropped).is_pending());
    drop((dropped, large, small));
    assert_eq!(free(&processor), (4, 64 << 10, 4));
}

#[tokio::test]
async fn a_dropped_job_stops_before_its_next_step() {
    let processor = processor(1, 64 << 20, 4);
    let before = free(&processor);
    let (release, blocked) = std_mpsc::channel::<()>();
    let (started, wait_started) = std_mpsc::channel();
    let gates = Mutex::new((started, blocked));
    let slow = fake(move || {
        let gates = gates.lock().unwrap();
        gates.0.send(()).unwrap();
        let _ = gates.1.recv();
    });

    let outputs = [output(OutputFormat::Png, None)];
    let mut job = Box::pin(process(&processor, slow, &outputs));
    assert!(futures::poll!(&mut job).is_pending());
    wait_started.recv().unwrap();

    // The thread is still busy, so its permits are not free yet.
    drop(job);
    assert_eq!(free(&processor).2, 0);
    release.send(()).unwrap();
    wait_until_free(&processor, before);
}

/// Every output of a job gets its own result.
#[tokio::test]
async fn one_failed_output_does_not_stop_the_others() {
    struct Broken;

    impl Transform for Broken {
        fn apply<'a>(&self, _image: Cow<'a, Image>) -> Result<Cow<'a, Image>> {
            panic!("expected in this test")
        }

        fn fingerprint(&self, out: &mut crate::transform::Fingerprint) {
            out.tag("broken");
        }
    }

    let outputs = [
        output(OutputFormat::Png, None),
        output(OutputFormat::Webp, Some(2)),
        output(OutputFormat::Jpeg, None),
    ];
    let mut pipelines: Vec<_> = outputs
        .iter()
        .map(|output| Pipeline::new(output).unwrap())
        .collect();
    pipelines[1].push_shared(Box::new(Broken));

    let (results, mut images) = mpsc::unbounded_channel();
    let work = Work {
        data: Bytes::new(),
        decoder: fake(|| ()),
        // As if two others were left out.
        indices: vec![1, 2, 4],
        pipelines,
        results,
        threads: threads(1),
    };
    work.run(oneshot::channel().0, &mut Needed(0));

    let mut indices = Vec::new();
    let mut errors = 0;
    while let Some(result) = images.recv().await {
        match result {
            Ok(image) => indices.push(image.index),
            Err(err) => {
                assert!(matches!(err, Error::InvalidImage(_)));
                errors += 1;
            }
        }
    }
    // The first and the last share a picture.
    assert_eq!((indices, errors), (vec![1, 4], 1));
}

#[test]
fn rejects_unusable_limits() {
    for limits in [
        Limits {
            max_jobs: 0,
            ..Limits::default()
        },
        Limits {
            max_job_threads: Some(0),
            ..Limits::default()
        },
        Limits {
            max_jobs: 2,
            max_job_threads: Some(3),
            ..Limits::default()
        },
        Limits {
            max_queue: 0,
            ..Limits::default()
        },
        Limits {
            max_memory: 0,
            ..Limits::default()
        },
        Limits {
            max_memory: 2 * FIXED_MEMORY,
            ..Limits::default()
        },
        Limits {
            max_job_memory: Some(0),
            ..Limits::default()
        },
        Limits {
            max_job_memory: Some(FIXED_MEMORY),
            ..Limits::default()
        },
        Limits {
            max_job_memory: Some(Limits::default().max_memory + 1),
            ..Limits::default()
        },
        Limits {
            max_memory: u64::MAX,
            ..Limits::default()
        },
    ] {
        let result = ImageProcessor::new(limits);
        assert!(matches!(result, Err(Error::InvalidConfig(_))), "{result:?}");
    }
}

/// A client that stops sending must not keep its place in the queue.
#[tokio::test(start_paused = true)]
async fn a_stalled_input_frees_the_queue() {
    let processor = processor(1, 64 << 20, 1);
    let job = || Job {
        outputs: vec![output(OutputFormat::Png, None)],
        max_pixels: 100,
    };
    let start = Instant::now();

    let stalled = stream::iter([Ok(Bytes::from_static(b"\x89PNG"))]).chain(stream::pending());
    let mut stalled = Box::pin(processor.process(stalled, job()));
    assert!(futures::poll!(&mut stalled).is_pending());
    let refused = processor.process(stream::empty(), job()).await;
    assert!(matches!(refused, Err(Error::Busy)));

    let Err(Error::Input(source)) = stalled.await else {
        panic!("expected an input error");
    };
    let source = source.downcast_ref::<io::Error>().unwrap();
    assert_eq!(source.kind(), io::ErrorKind::TimedOut);
    assert_eq!(start.elapsed(), TIMEOUT);
    assert_eq!(free(&processor), (1, 64 << 10, 1));
}

#[tokio::test]
async fn unused_memory_is_returned() {
    let processor = processor(1, 64 << 20, 1);
    let queue = processor.inner.queue.clone().try_acquire_owned().unwrap();
    let mut permits = processor
        .inner
        .admit(Place::new(queue), 40 << 20)
        .await
        .unwrap();

    permits.shrink_memory((10 << 20) - 1);
    assert_eq!(free(&processor).1, 54 << 10);
    // Never takes more.
    permits.shrink_memory(20 << 20);
    assert_eq!(free(&processor).1, 54 << 10);
    drop(permits);
    assert_eq!(free(&processor), (1, 64 << 10, 1));
}

/// RGBA without transparency needs no more memory than RGB once it is decoded.
#[test]
fn opaque_images_need_less_after_decoding() {
    struct Rgba(u8);

    impl Decoder for Rgba {
        fn format(&self) -> SourceFormat {
            SourceFormat::Png
        }

        fn matches(&self, _head: &[u8]) -> bool {
            true
        }

        fn header(&self, _data: &[u8]) -> Result<Header> {
            unreachable!()
        }

        fn decode(&self, _data: &[u8], _threads: usize) -> Result<Decoded> {
            let mut image = Image::zeroed(Shape::new(400, 300, true));
            image.data_mut().fill(self.0);
            Ok(Decoded {
                image,
                orientation: Orientation::NORMAL,
                profile: None,
            })
        }
    }

    const PIXELS: u64 = 400 * 300;
    let needed = |decoder: &'static dyn Decoder| {
        // The receiver has to stay, otherwise the job counts as dropped.
        let (results, _images) = mpsc::unbounded_channel();
        let work = Work {
            data: Bytes::new(),
            decoder,
            indices: vec![0],
            pipelines: vec![Pipeline::new(&output(OutputFormat::Webp, None)).unwrap()],
            results,
            threads: threads(1),
        };
        let mut needed = Needed(0);
        work.run(oneshot::channel().0, &mut needed);
        needed.0 - FIXED_MEMORY - PIXELS * 2 / 5 - (2 << 10)
    };

    // The buffer of the source keeps its 4 bytes per pixel.
    assert_eq!(needed(&Rgba(255)), PIXELS * (4 + 11));
    assert_eq!(needed(&Rgba(254)), PIXELS * (4 + 63));
}

/// One large image must leave memory for others.
#[tokio::test]
async fn one_job_cannot_take_all_the_memory() {
    const LIMIT: u64 = 32 << 20;

    let processor = processor(2, 2 * LIMIT, 4);
    let before = free(&processor);
    let outputs = [output(OutputFormat::Png, None)];

    // Fits into `max_memory`, but not into the half of it.
    let too_large = fake_with_memory(LIMIT - FIXED_MEMORY + 1, || ());
    let err = process(&processor, too_large, &outputs).await.unwrap_err();
    assert!(matches!(err, Error::TooLarge(_)));
    assert!(err.to_string().contains("`max_job_memory`"), "{err}");
    assert_eq!(free(&processor), before);

    let (release, blocked) = std_mpsc::channel::<()>();
    let blocked = Mutex::new(blocked);
    let largest = fake_with_memory(LIMIT - FIXED_MEMORY, move || {
        let _ = blocked.lock().unwrap().recv();
    });
    let mut running = Box::pin(process(&processor, largest, &outputs));
    assert!(futures::poll!(&mut running).is_pending());
    assert_eq!(free(&processor).1, 32 << 10);

    // A second one of this size would fit too, and a small one does.
    let small = process(&processor, fake(|| ()), &outputs).await.unwrap();
    assert_eq!(small.images.count().await, 1);

    drop(release);
    assert_eq!(running.await.unwrap().images.count().await, 1);
    wait_until_free(&processor, before);
}

/// The reader is a slow storage: results wait long after the job has ended.
#[tokio::test]
async fn results_hold_their_memory_until_they_are_dropped() {
    let processor = processor(1, 64 << 20, 4);
    let before = free(&processor);
    let outputs = [OutputFormat::Png, OutputFormat::Jpeg].map(|format| output(format, None));

    let processed = process(&processor, fake(|| ()), &outputs).await.unwrap();
    let images: Vec<_> = processed.images.map(Result::unwrap).collect().await;
    let units = |image: &ProcessedImage| image.size.div_ceil(MEMORY_UNIT) as usize;
    let sizes: Vec<_> = images.iter().map(units).collect();
    // The thread and the place in the queue are free, the memory is not.
    let held = sizes.iter().sum::<usize>();
    wait_until_free(&processor, (before.0, before.1 - held, before.2));

    let mut bodies = Vec::new();
    for mut image in images {
        bodies.push(image.body.next().await.unwrap().unwrap());
    }
    // One copy goes to the storage and one to the client.
    let copy = bodies[1].slice(1..2);
    drop(bodies);
    assert_eq!(free(&processor).1, before.1 - sizes[1]);
    drop(copy);
    assert_eq!(free(&processor), before);
}

/// A storage that does not keep up stops new jobs instead of filling the memory.
#[tokio::test(start_paused = true)]
async fn a_slow_reader_stops_new_jobs() {
    let processor = processor(1, 2 * (FIXED_MEMORY + (1 << 20)), 8);
    let before = free(&processor);
    let outputs = [output(OutputFormat::Png, None)];
    let mut unread = Vec::new();

    let err = loop {
        match process(&processor, fake(|| ()), &outputs).await {
            // What was let in is also finished.
            Ok(processed) => unread.push(
                processed
                    .images
                    .map(Result::unwrap)
                    .collect::<Vec<_>>()
                    .await,
            ),
            Err(err) => break err,
        }
        assert!(unread.len() < 10_000, "nothing limits unread results");
        // Its thread needs a moment, and the paused clock would not wait for it.
        while free(&processor).2 == 0 {
            thread::yield_now();
        }
    };
    assert!(matches!(err, Error::Busy), "{err:?}");

    drop(unread);
    wait_until_free(&processor, before);
    process(&processor, fake(|| ()), &outputs).await.unwrap();
}

/// Results of noise are larger than the estimate, which is made for photos.
#[tokio::test]
async fn a_result_above_the_estimate_takes_free_memory_or_fails() {
    let processor = processor(1, 64 << 20, 4);
    let total = free(&processor).1;
    let admit = |memory: u64| {
        let queue = processor.inner.queue.clone().try_acquire_owned().unwrap();
        processor.inner.admit(Place::new(queue), memory)
    };

    let mut permits = admit(4 << 20).await.unwrap();
    let large = permits
        .attach(vec![vec![0; 6 << 20], vec![0; 4 << 20]], 3 << 20)
        .unwrap();
    // Exactly the result and the rest, nothing twice.
    assert_eq!(free(&processor).1, total - (13 << 10));

    let err = permits
        .attach(vec![vec![0; 60 << 20]], 3 << 20)
        .unwrap_err();
    assert!(matches!(err, Error::Busy));
    assert_eq!(free(&processor).1, total - (13 << 10));

    drop(permits);
    assert_eq!(free(&processor).1, total - (10 << 10));
    drop(large);
    assert_eq!(free(&processor).1, total);
}

#[tokio::test]
async fn a_job_borrows_only_what_is_free() {
    let processor = ImageProcessor::new(Limits {
        max_jobs: 6,
        max_job_threads: Some(4),
        max_memory: 64 << 20,
        ..Limits::default()
    })
    .unwrap();
    let inner = &processor.inner;
    let threads = Threads {
        limit: inner.limits.job_threads(),
        jobs: inner.jobs.clone(),
        memory: inner.memory.clone(),
    };
    let work = |threads, memory| Parallel { threads, memory };
    let own = inner.jobs.clone().try_acquire_owned().unwrap();
    let before = free(&processor);

    // Not more than there is work for.
    assert_eq!(threads.borrow(work(1, 1 << 20)).count(), 1);
    assert_eq!(threads.borrow(work(2, 1 << 20)).count(), 2);
    assert_eq!(free(&processor), before);

    let first = threads.borrow(work(100, 1 << 20));
    assert_eq!(first.count(), 4);
    assert_eq!(free(&processor), (before.0, before.1 - (3 << 10), 2));
    // The rest, and then nothing.
    let second = threads.borrow(work(100, 0));
    assert_eq!((second.count(), free(&processor).2), (3, 0));
    assert_eq!(threads.borrow(work(100, 0)).count(), 1);
    drop((first, second));
    assert_eq!(free(&processor), before);

    // Memory for one more.
    assert_eq!(threads.borrow(work(100, 40 << 20)).count(), 2);
    // More than fits into the number of permits.
    assert_eq!(threads.borrow(work(100, u64::MAX)).count(), 1);
    assert_eq!(free(&processor), before);

    // Whoever waits gets a thread first.
    let all = inner.jobs.clone().try_acquire_many_owned(5).unwrap();
    let mut waiting = Box::pin(inner.jobs.clone().acquire_owned());
    assert!(futures::poll!(&mut waiting).is_pending());
    drop(own);
    assert_eq!(threads.borrow(work(100, 0)).count(), 1);
    drop((waiting.await.unwrap(), all));
}
