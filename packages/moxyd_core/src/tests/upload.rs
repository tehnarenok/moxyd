use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};

use OutputFormat::{Jpeg, Png, Webp};
use futures::StreamExt;

use super::*;

const NOTHING: [&str; 0] = [];

fn parts(data: Vec<u8>, size: usize) -> impl Stream<Item = Result<Bytes, BoxError>> + Send {
    let parts: Vec<_> = data
        .chunks(size)
        .map(|part| Ok(Bytes::copy_from_slice(part)))
        .collect();
    stream::iter(parts)
}

/// Names without the fingerprint.
fn names(env: &Env) -> Vec<String> {
    let mut names: Vec<_> = env
        .files()
        .into_iter()
        .map(|name| match (name.starts_with('_'), name.split_once('_')) {
            (false, Some((variant, rest))) => {
                format!("{variant}.{}", rest.split_once('.').unwrap().1)
            }
            _ => name,
        })
        .collect();
    names.sort();
    names
}

#[tokio::test]
async fn files() {
    let env = Env::new();
    let mut data = b"%PDF-1.7 ".to_vec();
    data.resize(50_000, b'x');
    for size in [1, 7, 8192, 50_000] {
        let area = area(USER, MediaType::Files);
        let body = parts(data.clone(), size);
        let uploaded = env.upload_stream(&area, None, body).await.unwrap();
        assert_eq!(uploaded.content_type, "application/pdf");
        assert_eq!(uploaded.size, 50_000);
        assert!(uploaded.serves_orig);
        assert_eq!(uploaded.info, MediaInfo::File);
        assert_eq!(uploaded.object.tenant, area.tenant);
        uploaded.object.validate().unwrap();
        let created = uploaded.object.id.get_timestamp().unwrap().to_unix();
        assert_eq!(created.0, NOW);

        let read = env.read(&uploaded.object, "_orig", &[]).await.unwrap();
        assert_eq!(read.extension, Some("pdf"));
        assert_eq!(body_of(read).await, data);
    }

    let empty = env.upload(&area(None, MediaType::Files), "").await.unwrap();
    assert_eq!((empty.size, empty.content_type), (0, types::UNKNOWN));
}

async fn body_of(read: Read) -> Vec<u8> {
    super::body(read).await
}

#[tokio::test]
async fn images() {
    let env = Env::new();
    let uploaded = env
        .upload(&area(USER, MediaType::Images), png(60, 50))
        .await
        .unwrap();
    assert_eq!(uploaded.content_type, "image/png");
    assert!(uploaded.serves_orig);
    let variant = |name: &str| UploadedVariant {
        name: name.into(),
        formats: vec![Webp, Png],
        tiles: None,
    };
    let info = MediaInfo::Image {
        width: 60,
        height: 50,
        variants: vec![variant("all"), variant("first"), variant("lazy")],
    };
    assert_eq!(uploaded.info, info);
    assert_eq!(
        names(&env),
        ["_meta", "_orig", "all.png", "all.webp", "first.webp"]
    );
    // `_meta` is the last one.
    let calls = env.take_calls();
    assert_eq!(calls.len(), 5);
    assert_eq!(calls.last(), Some(&(Op::Write, "_meta")));

    let env = Env::new();
    let uploaded = env.upload(&area(None, MediaType::Images), heic()).await;
    let uploaded = uploaded.unwrap();
    assert_eq!(uploaded.content_type, "image/heic");
    assert!(!uploaded.serves_orig);
    let MediaInfo::Image { variants, .. } = uploaded.info else {
        panic!("not an image");
    };
    assert!(variants.iter().all(|v| v.formats == [Webp, Jpeg]));
}

#[tokio::test]
async fn hash_in_the_meta() {
    let env = Env::with(|config| {
        let bucket = config.storage.buckets.get_mut(BUCKET).unwrap();
        bucket.encryption = false;
    });
    for (media, data) in [
        (MediaType::Files, b"some text".to_vec()),
        (MediaType::Images, png(60, 50)),
    ] {
        use sha2::Digest;
        let hash = sha2::Sha256::digest(&data);
        let hash: String = hash.iter().map(|byte| format!("{byte:02x}")).collect();
        let object = env.upload(&area(None, media), data).await.unwrap().object;

        let [a, b, c, d, ..] = *object.id.as_bytes();
        let media = match media {
            MediaType::Files => "_files",
            MediaType::Images => "_images",
        };
        let path = format!(
            "moxyd_data/{BUCKET}/_default/{media}/{a:02x}/{b:02x}/{c:02x}/{d:02x}/{}/_/_meta",
            object.id
        );
        let meta = std::fs::read_to_string(env.dir.path().join(path)).unwrap();
        assert!(meta.contains(&hash), "{meta}");
        assert_eq!(
            meta.contains(r#""image":{"width":60,"height":50,"alpha":false,"#),
            media == "_images"
        );
    }

    // What `moxyd_storage` keeps for itself.
    let result = env.upload(&area(None, MediaType::Files), "MOXY").await;
    assert!(matches!(result, Err(Error::TypeNotAllowed)));
}

#[tokio::test]
async fn limits_to_the_byte() {
    let env = Env::new();
    let image = png(60, 50);
    let size = image.len() as u64;
    let mut large_file = Vec::from("text");
    large_file.resize(MAX_FILE as usize + 1, 0);
    let mut large_image = image.clone();
    large_image.resize(MAX_IMAGE as usize + 1, 0);

    let upload = |media, data: Vec<u8>, announced: bool, token: Option<u64>| {
        let area = area(USER, media);
        let token = env.upload_token(&area, token);
        let core = env.core.clone();
        async move {
            let credentials = Credentials {
                upload_token: Some(&token),
                ..Default::default()
            };
            let size = announced.then_some(data.len() as u64);
            core.upload(&area, &credentials, size, parts(data, 1000))
                .await
        }
    };

    for announced in [true, false] {
        for (media, data, limit) in [
            // The token lowers the limit.
            (MediaType::Images, image.clone(), Some(size - 1)),
            (MediaType::Files, image.clone(), Some(size - 1)),
            // It cannot raise it.
            (MediaType::Files, large_file.clone(), Some(u64::MAX)),
            (MediaType::Files, large_file.clone(), None),
            (MediaType::Images, large_image.clone(), None),
        ] {
            let result = upload(media, data, announced, limit).await;
            assert!(matches!(result, Err(Error::TooLarge)), "{result:?}");
        }
        assert_eq!(env.files(), NOTHING);
    }
    for announced in [true, false] {
        for (media, data, limit) in [
            (MediaType::Images, image.clone(), Some(size)),
            (MediaType::Files, image.clone(), Some(size)),
            (
                MediaType::Files,
                large_file[..MAX_FILE as usize].to_vec(),
                None,
            ),
        ] {
            upload(media, data, announced, limit).await.unwrap();
        }
    }

    // The announced size is not trusted.
    let area = area(USER, MediaType::Images);
    for announced in [1, size + 5] {
        let body = parts(image.clone(), 1000);
        env.upload_stream(&area, Some(announced), body)
            .await
            .unwrap();
    }
    let result = env.upload(&area, png(1001, 1000)).await;
    assert!(matches!(result, Err(Error::TooLarge)));
    env.wait_until_idle().await;
}

#[tokio::test]
async fn allowed_types() {
    let check = async |allow: Option<&[&str]>, unknown, data: &[u8]| {
        let env = Env::with(|config| {
            let files = &mut config.buckets.get_mut(BUCKET).unwrap().files;
            let files = files.as_mut().unwrap();
            files.allow = allow.map(|names| names.iter().map(|&name| name.into()).collect());
            files.unknown = unknown;
        });
        let result = env
            .upload(&area(USER, MediaType::Files), data.to_vec())
            .await;
        if result.is_err() {
            assert_eq!(env.files(), NOTHING);
        }
        match result {
            Ok(_) => true,
            Err(Error::TypeNotAllowed) => false,
            Err(err) => panic!("{err}"),
        }
    };
    use Unknown::{Allow, Deny};

    assert!(check(None, Deny, b"%PDF-1.7").await);
    assert!(check(Some(&["zip", "pdf"]), Deny, b"%PDF-1.7").await);
    assert!(!check(Some(&["zip"]), Allow, b"%PDF-1.7").await);
    assert!(check(Some(&["png"]), Deny, &png(9, 9)).await);
    assert!(!check(None, Deny, b"text").await);
    assert!(check(None, Allow, b"text").await);
    assert!(check(Some(&["zip"]), Allow, b"text").await);
}

#[tokio::test]
async fn bad_images_are_refused() {
    let env = Env::new();
    let area = area(USER, MediaType::Images);
    for data in [&b"%PDF-1.7"[..], b"", b"text"] {
        let result = env.upload(&area, data).await;
        assert!(matches!(result, Err(Error::TypeNotAllowed)), "{data:?}");
    }
    for data in [damaged_png(), png(50, 50)[..20].to_vec()] {
        let result = env.upload(&area, data).await;
        assert!(matches!(result, Err(Error::InvalidImage(_))));
    }
    assert_eq!(env.take_calls(), []);

    // With only `lazy` variants, the pixels are not decoded.
    let env = Env::with(|config| {
        let images = &mut config.buckets.get_mut(BUCKET).unwrap().images;
        let variants = &mut images.as_mut().unwrap().variants;
        variants.retain(|name, _| name == "lazy");
    });
    let object = env.upload(&area, damaged_png()).await.unwrap().object;
    assert_eq!(names(&env), ["_meta", "_orig"]);
    let result = env.read(&object, "lazy", &[Webp]).await;
    assert!(matches!(result, Err(Error::InvalidImage(_))));
}

#[tokio::test]
async fn an_image_without_its_variants() {
    // Enough for small pictures, but not for this one.
    let env = Env::with(|config| {
        config.image_limits.max_job_memory = Some(3 << 20);
    });
    let area = area(USER, MediaType::Images);
    let object = env.upload(&area, png(1000, 1000)).await.unwrap().object;
    assert_eq!(names(&env), ["_meta", "_orig"]);
    env.take_calls();
    for name in ["all", "all.webp"] {
        let result = env.read(&object, name, &[Webp]).await;
        assert!(matches!(result, Err(Error::NotFound)), "{name}");
    }
    assert!(!env.take_calls().contains(&(Op::Read, "_orig")));
    env.read(&object, "_orig", &[]).await.unwrap();
}

#[tokio::test]
async fn a_heavy_variant_does_not_stop_the_others() {
    let env = Env::with(|config| heavy_variant(config, 8 << 20));
    let area = area(USER, MediaType::Images);
    env.upload(&area, png(1000, 1000)).await.unwrap();
    assert_eq!(
        names(&env),
        ["_meta", "_orig", "full.jpeg", "small.jpeg", "small.webp"]
    );
}

#[tokio::test]
async fn formats_that_do_not_fit_are_not_promised() {
    let env = Env::with(|config| heavy_variant(config, 8 << 20));
    let area = area(USER, MediaType::Images);
    let uploaded = env.upload(&area, png(1000, 1000)).await.unwrap();
    let MediaInfo::Image { variants, .. } = uploaded.info else {
        panic!("not an image");
    };
    let variant = |name: &str, formats: &[OutputFormat]| UploadedVariant {
        name: name.into(),
        formats: formats.into(),
        tiles: None,
    };
    assert_eq!(
        variants,
        [variant("full", &[Jpeg]), variant("small", &[Webp, Jpeg])]
    );
}

/// Decoding this PNG needs 5.8 MiB, and `small` alone 4.9 MiB.
#[tokio::test]
async fn promised_formats_can_be_read() {
    let env = Env::with(|config| heavy_variant(config, 11 << 19));
    let area = area(USER, MediaType::Images);
    let uploaded = env.upload(&area, png(1000, 1000)).await.unwrap();
    let MediaInfo::Image { variants, .. } = uploaded.info else {
        panic!("not an image");
    };
    for variant in variants {
        for format in variant.formats {
            let read = env.read(&uploaded.object, &variant.name, &[format]).await;
            assert!(read.is_ok(), "{} {format:?}: {read:?}", variant.name);
        }
    }
}

/// Needed to decide later which formats fit, without reading the original.
#[tokio::test]
async fn transparency_in_the_meta() {
    let env = Env::with(|config| {
        let bucket = config.storage.buckets.get_mut(BUCKET).unwrap();
        bucket.encryption = false;
    });
    let transparent = include_bytes!("../../../moxyd_image/testdata/transparent.png");
    for (data, alpha) in [(png(60, 50), false), (transparent.to_vec(), true)] {
        let object = env.upload(&area(USER, MediaType::Images), data).await;
        let id = object.unwrap().object.id.to_string();
        let meta = walk_to(env.dir.path(), &id).join("123/_meta");
        let meta: serde_json::Value =
            serde_json::from_slice(&std::fs::read(meta).unwrap()).unwrap();
        assert_eq!(meta["image"]["alpha"], alpha, "{meta}");
    }
}

#[tokio::test]
async fn failed_writes() {
    for media in [MediaType::Files, MediaType::Images] {
        for broken in ["_orig", "_meta"] {
            let env = Env::new();
            env.break_storage(move |op, part| match op {
                Op::Write if part_name(part) == broken => Action::Fail,
                _ => Action::Pass,
            });
            let result = env.upload(&area(USER, media), png(50, 50)).await;
            assert!(matches!(result, Err(Error::Storage(_))), "{broken}");
            assert_eq!(env.files(), NOTHING, "{media:?} {broken}");
        }
    }

    // Variants are made later.
    let env = Env::new();
    env.break_storage(|_, part| match part {
        Some(Part::Variant(_)) => Action::Fail,
        _ => Action::Pass,
    });
    let area = area(USER, MediaType::Images);
    let object = env.upload(&area, png(50, 50)).await.unwrap().object;
    assert_eq!(names(&env), ["_meta", "_orig"]);
    env.repair_storage();
    env.read(&object, "all", &[Webp]).await.unwrap();
}

#[tokio::test]
async fn slow_writes_of_images() {
    for (slow, expected) in [("_orig", false), ("_meta", false), ("variant", true)] {
        let env = Env::with(|config| config.limits.image_storage_timeout = ms(200));
        env.break_storage(move |op, part| match op {
            Op::Write if part_name(part) == slow => Action::Wait(HOUR),
            _ => Action::Pass,
        });
        let result = env
            .upload(&area(USER, MediaType::Images), png(50, 50))
            .await;
        assert_eq!(result.is_ok(), expected, "{slow}");
        match expected {
            true => assert_eq!(names(&env), ["_meta", "_orig"]),
            false => assert_eq!(env.files(), NOTHING, "{slow}"),
        }
        env.wait_until_idle().await;
    }
}

#[tokio::test]
async fn clients_that_go_away() {
    for media in [MediaType::Files, MediaType::Images] {
        // Before the last byte.
        let env = Env::new();
        let mut data = png(100, 100);
        let rest = data.split_off(9000);
        let broken = stream::iter([Ok(data.into()), Err("connection reset".into())]);
        let result = env.upload_stream(&area(USER, media), None, broken).await;
        assert!(matches!(result, Err(Error::Input(_))), "{result:?}");
        assert_eq!(env.files(), NOTHING);
        env.wait_until_idle().await;
        assert!(!rest.is_empty());

        // After it.
        env.break_storage(|op, _| match op {
            Op::Write => Action::Wait(ms(200)),
            _ => Action::Pass,
        });
        let area = area(USER, media);
        let upload = env.upload(&area, png(100, 100));
        assert!(tokio::time::timeout(ms(100), upload).await.is_err());
        wait_for(|| env.files().contains(&"_meta".into())).await;
    }
}

#[tokio::test]
async fn slow_clients() {
    let slow = |pause, count| {
        let data = png(100, 100);
        let size = data.len().div_ceil(count);
        parts(data, size).then(move |part| async move {
            tokio::time::sleep(pause).await;
            part
        })
    };
    let env = Env::with(|config| {
        config.limits.upload_idle_timeout = ms(300);
        config.limits.image_upload_timeout = ms(800);
    });
    let (files, images) = (area(USER, MediaType::Files), area(USER, MediaType::Images));

    // One long pause.
    for area in [&files, &images] {
        let result = env.upload_stream(area, None, slow(ms(1000), 2)).await;
        assert!(matches!(result, Err(Error::Timeout)));
    }
    // Many short ones: only an image is held in memory.
    let result = env.upload_stream(&images, None, slow(ms(100), 12)).await;
    assert!(matches!(result, Err(Error::Timeout)));
    assert_eq!(env.files(), NOTHING);
    env.upload_stream(&files, None, slow(ms(100), 12))
        .await
        .unwrap();
    env.wait_until_idle().await;
}

#[tokio::test]
async fn busy_without_waiting() {
    let env = Env::new();
    let images = area(USER, MediaType::Images);
    // Everything except 100 KiB is taken.
    let rest = env
        .core
        .inner
        .upload_memory
        .buffer(Some((8 << 20) - 102_400));
    let result = env.upload(&images, png(1000, 500)).await;
    assert!(matches!(result, Err(Error::Busy)));
    let body = parts(png(1000, 500), 1000);
    let result = env.upload_stream(&images, None, body).await;
    assert!(matches!(result, Err(Error::Busy)));
    // Small ones and files still work.
    env.upload(&images, png(50, 50)).await.unwrap();
    let files = area(USER, MediaType::Files);
    env.upload(&files, png(300, 300)).await.unwrap();
    drop(rest);
    env.upload(&images, png(1000, 500)).await.unwrap();
}

/// `upload_memory` is enough for every image that `max_size` allows, whether its
/// size is announced or not.
#[tokio::test]
async fn an_unknown_size_needs_no_more_memory() {
    let env = Env::with(|config| {
        // Not a multiple of the steps in which the memory grows.
        let limit = 1000 << 10;
        config.limits.upload_memory = limit;
        let images = config.buckets.get_mut(BUCKET).unwrap().images.as_mut();
        images.unwrap().max_size = limit.into();
    });
    let area = area(USER, MediaType::Images);
    let image = png(1000, 900);
    env.upload(&area, image.clone()).await.unwrap();
    env.wait_until_idle().await;
    let result = env.upload_stream(&area, None, parts(image, 1000)).await;
    assert!(result.is_ok(), "{result:?}");
}

/// Many slow uploads do not stop anyone from reading.
#[tokio::test]
async fn uploads_do_not_take_the_memory_of_reading() {
    let env = Env::new();
    let images = area(USER, MediaType::Images);
    let object = env.upload(&images, png(50, 50)).await.unwrap().object;
    let slow = || {
        // Enough to see that it is an image.
        let start = Bytes::from(png(50, 50)).slice(..100);
        let start = stream::iter([Ok(start)]);
        start.chain(stream::pending())
    };
    let uploads = futures::future::join_all(
        (0..20).map(|_| env.upload_stream(&images, Some(MAX_IMAGE), slow())),
    );
    let read = async {
        tokio::time::sleep(ms(200)).await;
        let result = env.upload(&images, png(50, 50)).await;
        assert!(matches!(result, Err(Error::Busy)), "{result:?}");
        env.read(&object, "lazy.webp", &[]).await.unwrap();
    };
    tokio::select! {
        _ = uploads => panic!("the uploads never end"),
        () = read => {}
    }
}

#[tokio::test]
async fn a_limit_for_uploads_of_files() {
    let env = Env::with(|config| config.limits.file_uploads = 2);
    let files = area(USER, MediaType::Files);
    let (end, ended) = futures::channel::oneshot::channel::<()>();
    let slow = stream::once(async move {
        let _ = ended.await;
        Ok(Bytes::from_static(b"end"))
    });
    let endless = env.upload_stream(&files, None, stream::pending());
    let slow = env.upload_stream(&files, None, slow);
    let others = async {
        tokio::time::sleep(ms(100)).await;
        let result = env.upload(&files, "text").await;
        assert!(matches!(result, Err(Error::Busy)), "{result:?}");
        // Images have their own limit.
        let images = area(USER, MediaType::Images);
        env.upload(&images, png(50, 50)).await.unwrap();
        end.send(()).unwrap();
        // Its place is free a moment later.
        let mut result = env.upload(&files, "text").await;
        for _ in 0..100 {
            if !matches!(result, Err(Error::Busy)) {
                break;
            }
            tokio::time::sleep(ms(50)).await;
            result = env.upload(&files, "text").await;
        }
        result.unwrap();
    };
    let slow_and_others = futures::future::join(slow, others);
    tokio::select! {
        _ = endless => panic!("it never ends"),
        (slow, ()) = slow_and_others => { slow.unwrap(); }
    }
}

/// Too much to do at the upload: everything is made a moment later.
#[tokio::test(flavor = "multi_thread")]
async fn variants_that_were_left_out() {
    let env = Env::with(|config| {
        config.image_limits.max_queue = 1;
        config.limits.upload_memory = 64 << 20;
        config.limits.source_memory = MAX_IMAGE;
    });
    let area = area(USER, MediaType::Images);
    let uploads = (0..30).map(|_| env.upload(&area, png(500, 500)));
    for uploaded in futures::future::join_all(uploads).await {
        uploaded.unwrap();
    }
    env.wait_until_idle().await;
    let expected = ["_meta", "_orig", "all.png", "all.webp", "first.webp"];
    let names = names(&env);
    for name in expected {
        assert_eq!(names.iter().filter(|other| *other == name).count(), 30);
    }
}

#[tokio::test]
async fn refusals_do_not_read_the_body() {
    static READ: AtomicUsize = AtomicUsize::new(0);
    let env = Env::new();
    let area = area(USER, MediaType::Images);
    let body = || {
        stream::poll_fn(|_| {
            READ.fetch_add(1, Relaxed);
            std::task::Poll::Ready(None)
        })
    };
    let result = env.upload_stream(&area, Some(MAX_IMAGE + 1), body()).await;
    assert!(matches!(result, Err(Error::TooLarge)));
    let none = Credentials::default();
    let result = env.core.upload(&area, &none, None, body()).await;
    assert!(matches!(result, Err(Error::Unauthorized(None))));
    assert_eq!(READ.load(Relaxed), 0);
}
