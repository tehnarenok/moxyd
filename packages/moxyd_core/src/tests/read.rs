use OutputFormat::{Jpeg, Png, Webp};
use futures::future::join_all;
use moxyd_image::probe;

use super::*;

const READ: Op = Op::Read;

async fn uploaded(env: &Env, data: Vec<u8>) -> ObjectId {
    let uploaded = env.upload(&area(USER, MediaType::Images), data).await;
    env.take_calls();
    uploaded.unwrap().object
}

#[tokio::test]
async fn originals() {
    let env = Env::new();
    let data: Vec<u8> = (0..70_000).map(|i| (i % 251) as u8).collect();
    let area = area(USER, MediaType::Files);
    let object = env.upload(&area, data.clone()).await.unwrap().object;
    env.take_calls();

    let read = env.read(&object, "_orig", &[]).await.unwrap();
    assert_eq!((read.size, read.range.clone()), (70_000, 0..70_000));
    assert_eq!(read.content_type, "application/octet-stream");
    assert_eq!((read.extension, read.media), (None, MediaType::Files));
    assert_eq!(body(read).await, data);
    let mut calls = env.take_calls();
    calls.sort_by_key(|call| call.1);
    assert_eq!(calls, [(READ, "_meta"), (READ, "_orig")]);

    let found = env.open(&object, "_orig", USER, &[]).unwrap();
    let etag = found.etag().unwrap().to_owned();
    let read = found.read(65_000..=66_000).await.unwrap();
    assert_eq!(read.etag, etag);
    assert_eq!((read.size, read.range.clone()), (70_000, 65_000..66_001));
    assert_eq!(body(read).await, data[65_000..66_001]);

    let found = env.open(&object, "_orig", USER, &[]).unwrap();
    let result = found.read(70_000..).await;
    assert!(matches!(
        result,
        Err(Error::RangeNotSatisfiable { size: 70_000 })
    ));

    let image = uploaded(&env, heic()).await;
    let read = env.read(&image, "_orig", &[]).await.unwrap();
    assert_eq!(read.content_type, "image/heic");
    assert_eq!(read.extension, Some("heic"));
    assert_eq!(body(read).await, heic());
}

#[tokio::test]
async fn stored_variants_need_no_meta() {
    let env = Env::new();
    let object = uploaded(&env, png(50, 50)).await;

    // Made at the upload.
    let read = env.read(&object, "all", &[Webp]).await.unwrap();
    assert_eq!(read.content_type, "image/webp");
    assert_eq!(read.extension, Some("webp"));
    assert_eq!(read.range, 0..read.size);
    let info = probe(&body(read).await).unwrap();
    assert_eq!((info.width, info.height), (40, 40));
    assert_eq!(env.take_calls(), [(READ, "variant")]);

    // Not made yet: looks for it, then loads `_meta` once and generates.
    let first = env.read(&object, "lazy", &[Webp]).await.unwrap();
    let etag = first.etag.clone();
    let first = body(first).await;
    env.wait_until_idle().await;
    assert_eq!(
        env.take_calls(),
        [
            (READ, "variant"),
            (READ, "_meta"),
            // Once more, in case it was stored in the meantime.
            (READ, "variant"),
            (READ, "_orig"),
            (Op::Write, "variant")
        ]
    );
    let second = env.read(&object, "lazy.webp", &[]).await.unwrap();
    assert_eq!(second.etag, etag);
    assert_eq!(body(second).await, first);
    assert_eq!(env.take_calls(), [(READ, "variant")]);
}

#[tokio::test]
async fn format_that_depends_on_the_source() {
    let env = Env::new();
    for (data, mime) in [
        (png(50, 50), "image/png"),
        (jpeg(), "image/jpeg"),
        (heic(), "image/jpeg"),
    ] {
        let object = uploaded(&env, data).await;
        for _ in 0..2 {
            let found = env.open(&object, "all", USER, &[Jpeg]).unwrap();
            assert_eq!(found.etag(), None);
            let read = found.read(..).await.unwrap();
            assert_eq!(read.content_type, mime);
            // The explicit name is the same file.
            let name = format!("all.{}", &mime[6..]);
            let found = env.open(&object, &name, USER, &[]).unwrap();
            assert_eq!(found.etag(), Some(&*read.etag));
            env.wait_until_idle().await;
        }
        env.take_calls();
        env.read(&object, "all", &[]).await.unwrap();
        assert_eq!(env.take_calls(), [(READ, "_meta"), (READ, "variant")]);
    }

    // Exists in the config, but not for this source.
    let object = uploaded(&env, jpeg()).await;
    let result = env.read(&object, "lazy.png", &[]).await;
    assert!(matches!(result, Err(Error::NotFound)));
    assert_eq!(env.take_calls(), [(READ, "variant"), (READ, "_meta")]);
}

/// The variants here have the size of the source.
fn full_size(config: &mut CoreConfig) {
    let images = config.buckets.get_mut(BUCKET).unwrap().images.as_mut();
    for variant in images.unwrap().variants.values_mut() {
        for output in variant.outputs.values_mut().flatten() {
            output.transform = TransformConfig::default();
        }
    }
}

#[tokio::test]
async fn too_wide_for_webp() {
    let env = Env::with(full_size);
    let uploaded = env
        .upload(&area(USER, MediaType::Images), png(16_384, 2))
        .await
        .unwrap();
    let MediaInfo::Image { variants, .. } = &uploaded.info else {
        panic!("not an image");
    };
    assert!(variants.iter().all(|variant| variant.formats == [Png]));
    let object = uploaded.object;
    env.take_calls();

    // `Found` expects WebP, the result is PNG. The original is not needed for
    // the decision.
    let found = env.open(&object, "all", USER, &[Webp]).unwrap();
    let expected = found.etag().unwrap().to_owned();
    let read = found.read(..).await.unwrap();
    assert_eq!(read.content_type, "image/png");
    assert_ne!(read.etag, expected);
    assert_eq!(
        env.take_calls(),
        [(READ, "variant"), (READ, "_meta"), (READ, "variant")]
    );
    // Not stored yet.
    let read = env.read(&object, "lazy", &[Webp]).await.unwrap();
    assert_eq!(read.content_type, "image/png");

    let result = env.read(&object, "all.webp", &[]).await;
    assert!(matches!(result, Err(Error::NotFound)));
}

/// Like a WebP that is too wide.
#[tokio::test]
async fn too_heavy_for_webp() {
    let env = Env::with(|config| heavy_variant(config, 8 << 20));
    let object = uploaded(&env, png(1000, 1000)).await;

    let read = env.read(&object, "full", &[Webp]).await.unwrap();
    assert_eq!(read.content_type, "image/jpeg");
    assert!(!env.take_calls().contains(&(READ, "_orig")));
    let result = env.read(&object, "full.webp", &[]).await;
    assert!(matches!(result, Err(Error::NotFound)), "{result:?}");
    assert!(!env.take_calls().contains(&(READ, "_orig")));

    // A higher limit applies to old objects at once.
    let core = env.restart(|config| heavy_variant(config, 64 << 20));
    let cookie = env.cookie(USER);
    let credentials = Credentials {
        cookies: vec![&cookie],
        ..Default::default()
    };
    let found = core.open(&path(&object, "full"), &credentials, &[Webp]);
    let read = found.unwrap().read(..).await.unwrap();
    assert_eq!(read.content_type, "image/webp");
}

/// `_meta` is enough to refuse it.
#[tokio::test]
async fn a_lower_limit_of_pixels_does_not_read_the_original() {
    let env = Env::new();
    let object = uploaded(&env, png(50, 50)).await;
    let core = env.restart(|config| {
        let images = config.buckets.get_mut(BUCKET).unwrap().images.as_mut();
        images.unwrap().max_pixels = 2000.into();
    });
    let cookie = env.cookie(USER);
    let credentials = Credentials {
        cookies: vec![&cookie],
        ..Default::default()
    };
    let found = core.open(&path(&object, "lazy.webp"), &credentials, &[]);
    let result = found.unwrap().read(..).await;
    assert!(matches!(result, Err(Error::TooLarge)), "{result:?}");
    let calls = internals::faults(&core).take_calls();
    assert!(!calls.contains(&(READ, Some(Part::Orig))), "{calls:?}");
}

#[tokio::test]
async fn missing_objects() {
    let env = Env::new();
    let mut object = uploaded(&env, png(50, 50)).await;
    let cookie = env.cookie(USER);
    let credentials = Credentials {
        cookies: vec![&cookie],
        ..Default::default()
    };
    assert!(env.core.exists(&object, &credentials).await.unwrap());
    assert_eq!(env.take_calls(), [(READ, "_meta")]);

    object.id = uuid::Uuid::new_v7(uuid::Timestamp::from_unix(uuid::NoContext, NOW, 0));
    assert!(!env.core.exists(&object, &credentials).await.unwrap());
    for name in ["_orig", "lazy", "lazy.webp"] {
        let result = env.read(&object, name, &[]).await;
        assert!(matches!(result, Err(Error::NotFound)), "{name}");
    }
    assert!(!env.take_calls().contains(&(Op::Write, "variant")));
}

#[tokio::test]
async fn moved_files_are_not_found() {
    // Encryption would notice only another id or name.
    let env = Env::new();
    let object = uploaded(&env, png(50, 50)).await;
    let moved = ObjectId {
        tenant: tenant(Some(("users", Some("124")))),
        ..object.clone()
    };
    let dir = walk_to(env.dir.path(), "123");
    std::fs::rename(&dir, dir.with_file_name("124")).unwrap();

    let place = Some(("users", Some("124")));
    let read = |name, accepted: &'static [OutputFormat]| {
        env.open(&moved, name, place, accepted).unwrap().read(..)
    };
    for result in [read("_orig", &[]).await, read("lazy", &[]).await] {
        assert!(matches!(result, Err(Error::NotFound)));
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn one_generation_for_all() {
    let env = Env::new();
    let object = uploaded(&env, png(500, 500)).await;
    env.break_storage(|op, part| match (op, part) {
        (READ, Some(Part::Orig)) => Action::Wait(ms(300)),
        _ => Action::Pass,
    });

    let reads = (0..100).map(|_| env.read(&object, "lazy.webp", &[]));
    let mut results = Vec::new();
    for read in join_all(reads).await {
        results.push(body(read.unwrap()).await);
    }
    assert!(results.iter().all(|result| *result == results[0]));
    env.wait_until_idle().await;
    let calls = env.take_calls();
    let count = |call| calls.iter().filter(|other| **other == call).count();
    assert_eq!(count((READ, "_orig")), 1);
    assert_eq!(count((READ, "_meta")), 1);
    assert_eq!(count((Op::Write, "variant")), 1);
}

/// The storage has said that there is no file, but the answer arrives only when
/// the generation of another request has ended.
#[tokio::test]
async fn a_late_answer_does_not_generate_again() {
    let env = Env::new();
    let object = uploaded(&env, png(50, 50)).await;
    internals::faults(&env.core).delay_next_answer(ms(1000));

    let late = env.read(&object, "lazy.webp", &[]);
    let other = async {
        tokio::time::sleep(ms(200)).await;
        env.read(&object, "lazy.webp", &[]).await.unwrap();
        env.wait_until_idle().await;
    };
    let (late, ()) = futures::future::join(late, other).await;
    late.unwrap();
    env.wait_until_idle().await;
    let calls = env.take_calls();
    let origs = calls.iter().filter(|call| **call == (READ, "_orig"));
    assert_eq!(origs.count(), 1, "{calls:?}");
}

#[tokio::test]
async fn goes_on_without_clients() {
    let env = Env::new();
    let object = uploaded(&env, png(50, 50)).await;
    let before = env.files().len();
    env.break_storage(|op, part| match (op, part) {
        (READ, Some(Part::Orig)) => Action::Wait(ms(200)),
        _ => Action::Pass,
    });

    let read = env.read(&object, "lazy.webp", &[]);
    assert!(tokio::time::timeout(ms(100), read).await.is_err());
    assert_eq!(env.files().len(), before);
    env.wait_until_idle().await;
    assert_eq!(env.files().len(), before + 1);
}

#[tokio::test]
async fn errors_are_shared_but_not_remembered() {
    let env = Env::new();
    let object = uploaded(&env, png(50, 50)).await;
    env.break_storage(|op, part| match (op, part) {
        (READ, Some(Part::Orig)) => Action::Fail,
        (READ, Some(Part::Meta)) => Action::Wait(ms(100)),
        _ => Action::Pass,
    });
    let results = join_all((0..10).map(|_| env.read(&object, "lazy.webp", &[]))).await;
    assert!(
        results
            .iter()
            .all(|result| matches!(result, Err(Error::Storage(_))))
    );
    let calls = env.take_calls();
    let origs = calls.iter().filter(|call| **call == (READ, "_orig"));
    assert_eq!(origs.count(), 1);

    env.repair_storage();
    env.read(&object, "lazy.webp", &[]).await.unwrap();
}

#[tokio::test]
async fn a_failed_write_of_a_variant() {
    let env = Env::new();
    let object = uploaded(&env, png(50, 50)).await;
    env.break_storage(|op, _| match op {
        Op::Write => Action::Fail,
        _ => Action::Pass,
    });
    // The client does not notice, and it is made again.
    for _ in 0..2 {
        env.read(&object, "lazy.webp", &[]).await.unwrap();
        env.wait_until_idle().await;
        assert!(env.take_calls().contains(&(READ, "_orig")));
    }
}

#[tokio::test]
async fn nobody_waits_for_the_write() {
    let env = Env::new();
    let object = uploaded(&env, png(50, 50)).await;
    env.break_storage(|op, _| match op {
        Op::Write => Action::Wait(ms(1000)),
        _ => Action::Pass,
    });
    let start = std::time::Instant::now();
    env.read(&object, "lazy.webp", &[]).await.unwrap();
    // Gets the same result, although it is not stored yet.
    env.read(&object, "lazy.webp", &[]).await.unwrap();
    assert!(start.elapsed() < ms(900));
    let calls = env.take_calls();
    let origs = calls.iter().filter(|call| **call == (READ, "_orig"));
    assert_eq!(origs.count(), 1);
}

/// Encrypting a large file takes long and does not pause.
#[tokio::test]
async fn the_answer_comes_before_the_write_begins() {
    let env = Env::new();
    let object = uploaded(&env, png(50, 50)).await;
    env.read(&object, "lazy.webp", &[]).await.unwrap();
    assert!(!env.take_calls().contains(&(Op::Write, "variant")));
    env.wait_until_idle().await;
    assert_eq!(env.take_calls(), [(Op::Write, "variant")]);
}

#[tokio::test]
async fn a_slow_storage_does_not_hold_memory_forever() {
    let env = Env::with(|config| config.limits.image_storage_timeout = ms(200));
    let object = uploaded(&env, png(50, 50)).await;
    env.break_storage(|op, part| match (op, part) {
        (READ, Some(Part::Orig)) => Action::Wait(HOUR),
        _ => Action::Pass,
    });
    let result = env.read(&object, "lazy.webp", &[]).await;
    assert!(matches!(result, Err(Error::Storage(_))));
    env.wait_until_idle().await;

    env.break_storage(|op, _| match op {
        Op::Write => Action::Wait(HOUR),
        _ => Action::Pass,
    });
    env.read(&object, "lazy.webp", &[]).await.unwrap();
    env.wait_until_idle().await;
}

/// The request ends, but the generation goes on waiting.
#[tokio::test]
async fn no_source_memory() {
    let env = Env::with(|config| config.limits.variant_wait = ms(200));
    let object = uploaded(&env, png(50, 50)).await;
    let before = env.files().len();
    let all = env.core.inner.source_memory.buffer(Some(8 << 20)).unwrap();
    let result = env.read(&object, "lazy.webp", &[]).await;
    assert!(matches!(result, Err(Error::Busy)));
    drop(all);
    env.wait_until_idle().await;
    assert_eq!(env.files().len(), before + 1);
    env.take_calls();
    env.read(&object, "lazy.webp", &[]).await.unwrap();
    assert_eq!(env.take_calls(), [(READ, "variant")]);
}

/// A page with many new images.
#[tokio::test(flavor = "multi_thread")]
async fn many_missing_variants_at_once() {
    let env = Env::with(|config| {
        config.image_limits.max_queue = 1;
        config.limits.source_memory = MAX_IMAGE;
    });
    let mut objects = Vec::new();
    for _ in 0..60 {
        objects.push(uploaded(&env, png(500, 500)).await);
    }
    let reads = objects
        .iter()
        .map(|object| env.read(object, "lazy.webp", &[]));
    for read in join_all(reads).await {
        read.unwrap();
    }
    env.wait_until_idle().await;
}

#[tokio::test]
async fn the_line_is_not_endless() {
    let env = Env::with(|config| {
        config.limits.max_waiting_variants = 2;
        config.limits.variant_wait = ms(100);
    });
    let object = uploaded(&env, png(50, 50)).await;
    let other = uploaded(&env, png(50, 50)).await;
    let all = env.core.inner.source_memory.buffer(Some(8 << 20)).unwrap();
    // Three have a turn and wait for memory, so they are not in the line.
    let names = [
        (&object, "lazy.webp"),
        (&object, "lazy.png"),
        (&object, "first.png"),
        (&other, "lazy.webp"),
        (&other, "lazy.png"),
    ];
    for (object, name) in names {
        let result = env.read(object, name, &[]).await;
        assert!(matches!(result, Err(Error::Busy)), "{name}");
    }
    let running = env.core.inner.running.len();
    let result = env.read(&other, "first.png", &[]).await;
    assert!(matches!(result, Err(Error::Busy)));
    assert_eq!((running, env.core.inner.running.len()), (5, 5));

    // Whoever still waits for a turn does not hold up the end.
    let started = std::time::Instant::now();
    let shutdown = env.core.shutdown(ms(5000));
    let free = async {
        tokio::time::sleep(ms(100)).await;
        drop(all);
    };
    futures::future::join(shutdown, free).await;
    assert!(started.elapsed() < ms(4000));
    assert!(env.core.inner.running.is_empty());
}

#[tokio::test]
async fn opening_needs_no_storage() {
    let env = Env::new();
    let object = uploaded(&env, png(50, 50)).await;
    env.break_storage(|_, _| Action::Fail);
    for name in ["_orig", "lazy", "all.webp"] {
        env.open(&object, name, USER, &[Webp]).unwrap();
    }
    assert_eq!(env.take_calls(), []);
    let result = env.read(&object, "all", &[Webp]).await;
    assert!(matches!(result, Err(Error::Storage(_))));
}
