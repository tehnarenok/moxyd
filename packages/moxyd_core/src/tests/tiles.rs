use std::sync::atomic::Ordering::Relaxed;

use OutputFormat::{Jpeg, Webp};
use futures::{StreamExt, future::join_all};
use moxyd_image::{TileIndex, probe};

use super::*;

const READ: (Op, &str) = (Op::Read, "variant");
const WRITE: (Op, &str) = (Op::Write, "variant");

fn images(config: &mut CoreConfig) -> &mut Images {
    let bucket = config.buckets.get_mut(BUCKET).unwrap();
    bucket.images.as_mut().unwrap()
}

/// `zoom` with tiles of 128 pixels, and `lazy` without.
fn with_tiles(mode: Mode, formats: &[OutputFormat]) -> impl FnOnce(&mut CoreConfig) {
    let mut zoom = variant(mode, 20, formats, formats);
    for output in zoom.outputs.values_mut().flatten() {
        output.transform = TransformConfig::default();
        output.tiles = Some(128);
    }
    move |config| {
        let images = images(config);
        images.variants.retain(|name, _| name == "lazy");
        images.variants.insert("zoom".into(), zoom);
    }
}

async fn uploaded(env: &Env, data: Vec<u8>) -> ObjectId {
    let uploaded = env.upload(&area(USER, MediaType::Images), data).await;
    env.wait_until_idle().await;
    env.take_calls();
    uploaded.unwrap().object
}

/// Cannot be compressed.
fn noise(width: u32, height: u32) -> Vec<u8> {
    let mut noise = 1_u32;
    let data: Vec<u8> = (0..width * height)
        .map(|_| {
            noise ^= noise << 13;
            noise ^= noise >> 17;
            noise ^= noise << 5;
            (noise >> 24) as u8
        })
        .collect();
    png_of(width, height, &data)
}

fn count(calls: &[(Op, &str)], call: (Op, &str)) -> usize {
    calls.iter().filter(|other| **other == call).count()
}

/// The path of the only file with tiles.
fn tiles_file(env: &Env) -> std::path::PathBuf {
    let files = env.files();
    let name = files.iter().find(|name| name.ends_with(".tiles")).unwrap();
    walk_to(env.dir.path(), name)
}

#[tokio::test]
async fn every_tile_of_an_image() {
    let env = Env::with(with_tiles(Mode::Lazy, &[Webp, Jpeg]));
    let object = uploaded(&env, png(500, 300)).await;
    let mut seen = Vec::new();
    for round in 0..2 {
        for (z, columns, rows, last) in [
            (0, 1, 1, (125, 75)),
            (1, 2, 2, (122, 22)),
            (2, 4, 3, (116, 44)),
        ] {
            for (x, y) in (0..rows).flat_map(|y| (0..columns).map(move |x| (x, y))) {
                let name = format!("zoom@{z}_{x}_{y}.webp");
                let found = env.open(&object, &name, USER, &[]).unwrap();
                let etag = found.etag().unwrap().to_owned();
                let read = found.read(..).await.unwrap();
                assert_eq!(read.etag, etag);
                assert_eq!(read.content_type, "image/webp");
                assert_eq!(read.range, 0..read.size);
                let size = read.size;
                let data = body(read).await;
                assert_eq!(data.len() as u64, size);
                let info = probe(&data).unwrap();
                let expected = (
                    if x + 1 == columns { last.0 } else { 128 },
                    if y + 1 == rows { last.1 } else { 128 },
                );
                assert_eq!((info.width, info.height), expected, "{name}");
                match round {
                    0 => seen.push((etag, data)),
                    // From the storage, the same as when it was just made.
                    _ => assert!(seen.contains(&(etag, data)), "{name}"),
                }
            }
        }
        env.wait_until_idle().await;
        let writes = env.take_calls();
        let writes = writes.iter().filter(|call| **call == WRITE).count();
        assert_eq!(writes, 1 - round);
    }
    let etags: std::collections::HashSet<_> = seen.iter().map(|(etag, _)| etag).collect();
    assert_eq!(etags.len(), 1 + 4 + 12);

    // `Accept` decides, as for every variant.
    let read = env.read(&object, "zoom@0_0_0", &[Webp]).await.unwrap();
    assert_eq!(read.content_type, "image/webp");
    let read = env.read(&object, "zoom@0_0_0", &[]).await.unwrap();
    assert_eq!(read.content_type, "image/jpeg");
}

#[tokio::test]
async fn names_that_do_not_exist() {
    let env = Env::with(with_tiles(Mode::Sync, &[Webp]));
    let object = uploaded(&env, png(500, 300)).await;
    let missing = async |name: &str| {
        let result = match env.open(&object, name, USER, &[]) {
            Ok(found) => found.read(..).await,
            Err(err) => Err(err),
        };
        assert!(matches!(result, Err(Error::NotFound)), "{name}: {result:?}");
    };
    for name in [
        "zoom",
        "zoom.webp",
        "zoom.tiles",
        "zoom@0_0_0.jpeg",
        "lazy@0_0_0",
        "lazy.json",
        "zoom@0_0_0.json",
    ] {
        missing(name).await;
    }
    assert_eq!(env.take_calls(), []);
    let outside = ["zoom@0_1_0", "zoom@2_4_0", "zoom@2_0_3", "zoom@3_0_0"];
    for name in outside {
        missing(name).await;
        assert_eq!(env.take_calls(), [READ], "{name}");
    }

    // Also if the file was just made.
    std::fs::remove_file(tiles_file(&env)).unwrap();
    env.break_storage(|op, _| match op {
        Op::Write => Action::Wait(ms(500)),
        _ => Action::Pass,
    });
    for name in outside {
        missing(name).await;
    }
    env.read(&object, "zoom@2_3_2", &[]).await.unwrap();
}

#[tokio::test]
async fn one_or_two_reads_for_a_tile() {
    // The first level alone is smaller than 64 KiB, all of them are not.
    let env = Env::with(with_tiles(Mode::Sync, &[Webp]));
    let object = uploaded(&env, noise(1000, 700)).await;
    let first = env.read(&object, "zoom@0_0_0.webp", &[]).await.unwrap();
    body(first).await;
    assert_eq!(env.take_calls(), [READ]);
    let last = env.read(&object, "zoom@3_7_5.webp", &[]).await.unwrap();
    let info = probe(&body(last).await).unwrap();
    assert_eq!((info.width, info.height), (1000 - 7 * 128, 700 - 5 * 128));
    assert_eq!(env.take_calls(), [READ, READ]);
}

#[tokio::test(flavor = "multi_thread")]
async fn many_tiles_make_the_file_once() {
    let env = Env::with(with_tiles(Mode::Lazy, &[Webp]));
    let object = uploaded(&env, png(1000, 1000)).await;
    env.break_storage(|op, part| match (op, part) {
        (Op::Read, Some(Part::Orig)) => Action::Wait(ms(300)),
        _ => Action::Pass,
    });
    let reads = (0..60).map(|index| {
        let (env, object) = (&env, &object);
        async move {
            let name = format!("zoom@3_{}_{}.webp", index % 8, index / 8);
            env.read(object, &name, &[]).await
        }
    });
    for read in join_all(reads).await {
        probe(&body(read.unwrap()).await).unwrap();
    }
    env.wait_until_idle().await;
    let calls = env.take_calls();
    assert_eq!(count(&calls, (Op::Read, "_orig")), 1);
    assert_eq!(count(&calls, WRITE), 1);
}

/// While the file is written, the storage is not asked for it.
#[tokio::test]
async fn tiles_that_were_just_made_come_from_memory() {
    let env = Env::with(with_tiles(Mode::Lazy, &[Webp]));
    let object = uploaded(&env, png(500, 300)).await;
    env.break_storage(|op, _| match op {
        Op::Write => Action::Wait(ms(1000)),
        _ => Action::Pass,
    });
    env.read(&object, "zoom@2_0_0", &[]).await.unwrap();
    env.take_calls();
    env.read(&object, "zoom@2_1_0", &[]).await.unwrap();
    assert_eq!(env.take_calls(), []);
}

#[tokio::test]
async fn damaged_files_are_errors_of_the_storage() {
    let env = Env::with(|config| {
        config.storage.buckets.get_mut(BUCKET).unwrap().encryption = false;
        with_tiles(Mode::Sync, &[Webp])(config);
    });
    let object = uploaded(&env, png(500, 300)).await;
    let path = tiles_file(&env);
    let good = std::fs::read(&path).unwrap();
    TileIndex::read(&good, good.len() as u64).unwrap();
    let mut offsets = good.clone();
    offsets[20] = 0xff;
    let short = good.len() - 1;
    for damaged in [&b""[..], b"TILE", &good[..60], &good[..short], &offsets] {
        std::fs::write(&path, damaged).unwrap();
        let result = env.read(&object, "zoom@0_0_0", &[]).await;
        assert!(matches!(result, Err(Error::Storage(_))), "{result:?}");
    }
    std::fs::write(&path, &good).unwrap();
    env.read(&object, "zoom@0_0_0", &[]).await.unwrap();
}

#[tokio::test]
async fn what_a_viewer_has_to_know() {
    let env = Env::with(with_tiles(Mode::Lazy, &[Webp, Jpeg]));
    let area = area(USER, MediaType::Images);
    let uploaded = env.upload(&area, png(500, 300)).await.unwrap();
    let MediaInfo::Image { variants, .. } = &uploaded.info else {
        panic!("not an image");
    };
    let zoom = variants.iter().find(|variant| variant.name == "zoom");
    let zoom = zoom.unwrap();
    let expected = TilesInfo {
        size: 128,
        max_zoom: 2,
        width: 500,
        height: 300,
    };
    assert_eq!(zoom.tiles, Some(expected));
    let lazy = variants.iter().find(|variant| variant.name == "lazy");
    assert_eq!(lazy.unwrap().tiles, None);

    env.wait_until_idle().await;
    env.take_calls();
    let read = env.read(&uploaded.object, "zoom.json", &[]).await.unwrap();
    assert_eq!(read.content_type, "application/json");
    let etag = read.etag.clone();
    let json = String::from_utf8(body(read).await).unwrap();
    assert_eq!(
        json,
        r#"{"formats":["webp","jpeg"],"tiles":{"size":128,"max_zoom":2,"width":500,"height":300}}"#
    );
    assert_eq!(env.take_calls(), [(Op::Read, "_meta")]);
    let again = env.read(&uploaded.object, "zoom.json", &[]).await.unwrap();
    assert_eq!(again.etag, etag);

    let mut missing = uploaded.object;
    missing.id = uuid::Uuid::new_v7(uuid::Timestamp::from_unix(uuid::NoContext, NOW, 0));
    let result = env.read(&missing, "zoom.json", &[]).await;
    assert!(matches!(result, Err(Error::NotFound)));
}

/// The backend signs once, for all tiles.
#[tokio::test]
async fn one_signature_for_all_tiles() {
    let env = Env::with(with_tiles(Mode::Lazy, &[Webp]));
    let object = uploaded(&env, png(500, 300)).await;
    let sign = |name| access::sign(&env.signer, &object, name, NOW);
    let open = |query: &str, name| {
        let credentials = Credentials {
            query,
            ..Default::default()
        };
        env.core.open(&path(&object, name), &credentials, &[])
    };

    let template = sign(UrlName::Template);
    for name in ["zoom@0_0_0", "zoom@2_3_2.webp", "zoom.json", "lazy"] {
        open(&template, name).unwrap().read(..).await.unwrap();
    }
    let zoom = sign(UrlName::Variant("zoom".into()));
    let refused = open(&zoom, "zoom@0_0_0");
    assert!(matches!(
        refused,
        Err(Error::Unauthorized(_) | Error::Forbidden)
    ));
    let one = sign(UrlName::Variant("zoom@1_0_0.webp".into()));
    open(&one, "zoom@1_0_0.webp").unwrap();
    assert!(open(&one, "zoom@1_1_0.webp").is_err());
}

/// A limit for each source format, as soon as the format is known.
#[tokio::test]
async fn limits_per_format() {
    let env = Env::with(|config| {
        let images = images(config);
        images.max_size = SourceLimit::new(|format| match format {
            SourceFormat::Png => 5000,
            _ => MAX_IMAGE,
        });
        images.max_pixels = SourceLimit::new(|format| match format {
            SourceFormat::Jpeg => 10,
            _ => 1000,
        });
    });
    let area = area(USER, MediaType::Images);
    env.upload(&area, png(10, 100)).await.unwrap();
    for data in [png(10, 101), png(80, 80), jpeg()] {
        let result = env.upload(&area, data.clone()).await;
        assert!(matches!(result, Err(Error::TooLarge)), "{result:?}");
        // Not announced.
        let body = stream::iter([Ok(data.into())]);
        let result = env.upload_stream(&area, None, body).await;
        assert!(matches!(result, Err(Error::TooLarge)), "{result:?}");
    }

    // The rest of the body is not read.
    let start = Bytes::from(png(80, 80)).slice(..100);
    let body = stream::iter([Ok(start)]).chain(stream::pending());
    let result = env.upload_stream(&area, Some(6000), body).await;
    assert!(matches!(result, Err(Error::TooLarge)), "{result:?}");
}

/// Generations that wait or work.
fn running(env: &Env) -> usize {
    env.core.inner.running.len()
}

/// Several scans at once do not take all turns from ordinary images.
#[tokio::test]
async fn one_file_with_tiles_at_a_time() {
    let env = Env::with(with_tiles(Mode::Lazy, &[Webp]));
    let ordinary = uploaded(&env, png(50, 50)).await;
    let mut scans = Vec::new();
    // More than there are turns.
    for _ in 0..5 {
        scans.push(uploaded(&env, png(500, 300)).await);
    }
    // The first read of an original, which is one of a scan, does not end.
    let is_first = std::sync::atomic::AtomicBool::new(true);
    env.break_storage(move |op, part| match (op, part) {
        (Op::Read, Some(Part::Orig)) if is_first.swap(false, Relaxed) => Action::Wait(ms(1500)),
        _ => Action::Pass,
    });
    let scans = join_all(
        scans
            .iter()
            .map(|scan| env.read(scan, "zoom@0_0_0.webp", &[])),
    );
    let ordinary = async {
        wait_for(|| running(&env) == 5).await;
        tokio::time::sleep(ms(200)).await;
        env.read(&ordinary, "lazy.webp", &[]).await.unwrap();
        // The others still wait for the first one.
        assert_eq!(count(&env.take_calls(), (Op::Read, "_orig")), 2);
        assert!(running(&env) >= 5);
    };
    let (scans, ()) = futures::future::join(scans, ordinary).await;
    for scan in scans {
        scan.unwrap();
    }
}

/// The second one would wait for memory, and everything behind it too.
#[tokio::test]
async fn one_very_large_original_at_a_time() {
    let data = noise(200, 200);
    let size = data.len() as u64;
    let env = Env::with(|config| {
        config.limits.source_memory = size * 3 / 2;
        images(config).max_size = size.into();
    });
    let ordinary = uploaded(&env, png(50, 50)).await;
    let large = [
        uploaded(&env, data.clone()).await,
        uploaded(&env, data).await,
    ];
    env.break_storage(move |op, part| match (op, part) {
        (Op::Read, Some(Part::Orig)) => Action::Wait(ms(700)),
        _ => Action::Pass,
    });
    let started = std::time::Instant::now();
    let large = large.iter().map(|object| async {
        env.read(object, "lazy.webp", &[]).await.unwrap();
        started.elapsed()
    });
    let ordinary = async {
        wait_for(|| running(&env) == 2).await;
        tokio::time::sleep(ms(100)).await;
        env.read(&ordinary, "lazy.webp", &[]).await.unwrap();
        started.elapsed()
    };
    let (large, ordinary) = futures::future::join(join_all(large), ordinary).await;
    assert!(ordinary < *large.iter().max().unwrap(), "{large:?}");
    assert!(large.iter().max().unwrap() >= &ms(1400), "{large:?}");
}

/// Who waits for tiles or for a large original does not hold up the end.
#[tokio::test]
async fn shutdown_while_tiles_wait() {
    let env = Env::with(with_tiles(Mode::Lazy, &[Webp]));
    let scans = [
        uploaded(&env, png(500, 300)).await,
        uploaded(&env, png(500, 300)).await,
    ];
    env.break_storage(|op, part| match (op, part) {
        (Op::Read, Some(Part::Orig)) => Action::Wait(ms(500)),
        _ => Action::Pass,
    });
    let reads = scans
        .iter()
        .map(|scan| env.read(scan, "zoom@0_0_0.webp", &[]));
    let shutdown = async {
        wait_for(|| running(&env) == 2).await;
        tokio::time::sleep(ms(100)).await;
        env.core.shutdown(ms(5000)).await;
    };
    let (reads, ()) = futures::future::join(join_all(reads), shutdown).await;
    let busy = reads.iter().filter(|read| matches!(read, Err(Error::Busy)));
    assert_eq!(busy.count(), 1, "{reads:?}");
    assert_eq!(running(&env), 0);
}
