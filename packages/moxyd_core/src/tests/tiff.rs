//! Uploads of TIFF, which are stored before they are checked.

use futures::StreamExt;
use moxyd_image::internals::tiff::{LONG, Tiff};

use super::*;

const NOTHING: [&str; 0] = [];

/// 270 KB, in strips.
fn scan() -> Tiff {
    let pixels: Vec<u8> = (0..270_000).map(|index| (index % 251) as u8).collect();
    Tiff::rgb((300, 300), &pixels).rows_per_strip(20)
}

fn parts(data: &[u8]) -> impl Stream<Item = Result<Bytes, BoxError>> + Send + use<> {
    let parts: Vec<_> = data
        .chunks(10_000)
        .map(|part| Ok(Bytes::copy_from_slice(part)))
        .collect();
    stream::iter(parts)
}

fn images() -> UploadPath {
    area(USER, MediaType::Images)
}

fn count(calls: &[(Op, &str)], call: (Op, &str)) -> usize {
    calls.iter().filter(|other| **other == call).count()
}

#[tokio::test]
async fn stored_and_checked() {
    for (data, reads) in [
        (scan().build(), 2),
        (scan().description_first().build(), 1),
        (Tiff::rgb((2, 2), &[9; 12]).build(), 1),
    ] {
        // Not enough for the file, and never used.
        let env = Env::with(|config| {
            config.limits.upload_memory = 1024;
            let images = config.buckets.get_mut(BUCKET).unwrap().images.as_mut();
            images.unwrap().max_size = SourceLimit::new(|format| match format {
                SourceFormat::Tiff => MAX_IMAGE,
                _ => 1024,
            });
        });
        let uploaded = env.upload_stream(&images(), None, parts(&data)).await;
        let uploaded = uploaded.unwrap();
        // One line after the other: `_orig`, what describes it, and `_meta`. Only
        // then the variants, which also begin with a read.
        let mut calls = env.take_calls();
        assert_eq!(calls[0], (Op::Write, "_orig"));
        assert_eq!(calls[1..=reads], vec![(Op::Read, "_orig"); reads]);
        assert_eq!(calls[reads + 1], (Op::Write, "_meta"));

        assert_eq!(uploaded.content_type, "image/tiff");
        assert_eq!(uploaded.size, data.len() as u64);
        assert!(uploaded.serves_orig);
        let MediaInfo::Image {
            width, variants, ..
        } = uploaded.info
        else {
            panic!("not an image");
        };
        assert!([300, 2].contains(&width));
        let names: Vec<_> = variants.iter().map(|variant| &variant.name[..]).collect();
        assert_eq!(names, ["all", "first", "lazy"]);

        let read = env.read(&uploaded.object, "_orig", &[]).await.unwrap();
        assert_eq!(read.extension, Some("tif"));
        // Whoever asks at once waits for it, the others are made too.
        env.read(&uploaded.object, "all.webp", &[]).await.unwrap();
        env.wait_until_idle().await;
        // Some may have been written before the answer was looked at.
        calls.extend(env.take_calls());
        assert_eq!(count(&calls, (Op::Write, "variant")), 3);
        assert_eq!(env.files().len(), 5);
    }
}

#[tokio::test]
async fn the_answer_does_not_wait_for_variants() {
    let env = Env::new();
    env.break_storage(|_, part| match part {
        Some(Part::Variant(_)) => Action::Wait(HOUR),
        _ => Action::Pass,
    });
    let area = images();
    let upload = env.upload(&area, scan().build());
    let uploaded = tokio::time::timeout(ms(5000), upload).await.unwrap();
    uploaded.unwrap();
    assert_eq!(env.files(), ["_meta", "_orig"]);
}

#[tokio::test]
async fn refused_files_leave_nothing() {
    let whole = scan().description_first().build();
    let mut too_large = scan().build();
    too_large.resize(MAX_IMAGE as usize + 1, 0);
    let one_strip =
        |size: (u32, u32)| Tiff::rgb(size, &vec![0; (size.0 * size.1 * 3) as usize]).build();
    let env = Env::with(|config| {
        let images = config.buckets.get_mut(BUCKET).unwrap().images.as_mut();
        images.unwrap().max_pixels = 90_000.into();
    });
    let kind = |err: &Error| match err {
        Error::TooLarge => "too large",
        Error::InvalidImage(_) => "damaged",
        Error::TypeNotAllowed => "not allowed",
        _ => "something else",
    };
    for (name, data, expected) in [
        ("too many bytes", too_large, "too large"),
        ("too many pixels", one_strip((300, 301)), "too large"),
        ("cut off", whole[..whole.len() - 1].to_vec(), "damaged"),
        ("only the start", whole[..8].to_vec(), "damaged"),
        (
            "no description",
            scan().build()[..100_000].to_vec(),
            "damaged",
        ),
        (
            "a preview",
            scan().tag(254, LONG, &[1]).build(),
            "not allowed",
        ),
    ] {
        for size in [Some(data.len() as u64), None] {
            let result = env.upload_stream(&images(), size, parts(&data)).await;
            let err = result.unwrap_err();
            assert_eq!(kind(&err), expected, "{name}: {err:?}");
            assert_eq!(env.files(), NOTHING, "{name}");
        }
    }
    env.upload(&images(), one_strip((300, 300))).await.unwrap();
}

#[tokio::test]
async fn storage_that_fails() {
    for (broken, part, action) in [
        (Op::Write, "_orig", Action::Fail),
        (Op::Read, "_orig", Action::Fail),
        (Op::Write, "_meta", Action::Fail),
        // Too slow. The first one is only as slow as the client may be.
        (Op::Read, "_orig", Action::Wait(HOUR)),
        (Op::Write, "_meta", Action::Wait(HOUR)),
    ] {
        let env = Env::with(|config| config.limits.image_storage_timeout = ms(300));
        env.break_storage(
            move |op, other| match (op, part_name(other)) == (broken, part) {
                true => action,
                false => Action::Pass,
            },
        );
        let result = env.upload(&images(), scan().build()).await;
        assert!(matches!(result, Err(Error::Storage(_))), "{result:?}");
        assert_eq!(env.files(), NOTHING, "{broken:?} {part} {action:?}");
    }
}

#[tokio::test]
async fn slow_clients_and_those_that_go_away() {
    let env = Env::with(|config| {
        config.limits.upload_idle_timeout = ms(300);
        config.limits.image_upload_timeout = ms(500);
    });
    let data = scan().build();
    let slow = |pause| {
        parts(&data).then(move |part| async move {
            tokio::time::sleep(pause).await;
            part
        })
    };
    // Longer than `image_upload_timeout`, because it holds no memory.
    env.upload_stream(&images(), None, slow(ms(40)))
        .await
        .unwrap();
    env.wait_until_idle().await;
    let before = env.files();

    let start = Bytes::copy_from_slice(&data[..100_000]);
    let pause = stream::iter([Ok(start.clone())]).chain(stream::pending());
    let result = env.upload_stream(&images(), None, pause).await;
    assert!(matches!(result, Err(Error::Timeout)), "{result:?}");
    let broken = stream::iter([Ok(start), Err("connection reset".into())]);
    let result = env.upload_stream(&images(), None, broken).await;
    assert!(matches!(result, Err(Error::Input(_))), "{result:?}");
    assert_eq!(env.files(), before);
}

#[tokio::test]
async fn a_place_among_the_files() {
    let env = Env::with(|config| config.limits.file_uploads = 1);
    let files = area(USER, MediaType::Files);
    let endless = env.upload_stream(&files, None, stream::pending());
    let others = async {
        tokio::time::sleep(ms(100)).await;
        let result = env.upload(&images(), scan().build()).await;
        assert!(matches!(result, Err(Error::Busy)), "{result:?}");
        env.upload(&images(), png(50, 50)).await.unwrap();
    };
    tokio::select! {
        _ = endless => panic!("it never ends"),
        () = others => {}
    }
}

#[tokio::test]
async fn a_token_works_once() {
    let env = Env::new();
    let area = images();
    let token = env.upload_token(&area, None);
    let upload = async |data: Vec<u8>| {
        let credentials = Credentials {
            upload_token: Some(&token),
            ..Default::default()
        };
        let body = stream::iter([Ok(data.into())]);
        env.core.upload(&area, &credentials, None, body).await
    };
    // A file that is refused does not use it up.
    let preview = scan().tag(254, LONG, &[1]).build();
    assert!(matches!(upload(preview).await, Err(Error::TypeNotAllowed)));

    let first = upload(scan().build()).await.unwrap();
    assert_eq!(first.repeated, None);
    let again = upload(scan().build()).await.unwrap();
    assert!(again.repeated.is_some());
    assert_eq!((again.object, again.info), (first.object, first.info));
    env.wait_until_idle().await;
    assert_eq!(count_of(&env, "_orig"), 1);
}

fn count_of(env: &Env, name: &str) -> usize {
    env.files().iter().filter(|other| *other == name).count()
}
