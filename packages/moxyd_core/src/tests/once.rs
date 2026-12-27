//! Write tokens that work once.

use futures::future::join_all;
use sha2::Digest;

use super::*;

/// Written out independently of the crates.
fn used_file(env: &Env, token: &str) -> std::path::PathBuf {
    let (signed, _) = token.rsplit_once('.').unwrap();
    let hash = sha2::Sha256::digest(signed);
    let hash: String = hash.iter().map(|byte| format!("{byte:02x}")).collect();
    let day = (NOW + 3600) / 86_400;
    env.dir.path().join(format!("moxyd_used/{day}/{hash}"))
}

async fn send(core: &Core, area: &UploadPath, token: &str, data: Vec<u8>) -> Result<Uploaded> {
    let size = data.len() as u64;
    let body = stream::iter([Ok(Bytes::from(data))]);
    let credentials = Credentials {
        upload_token: Some(token),
        ..Default::default()
    };
    core.upload(area, &credentials, Some(size), body).await
}

#[tokio::test]
async fn the_same_answer_again() {
    let env = Env::new();
    for media in [MediaType::Files, MediaType::Images] {
        let area = area(USER, media);
        let token = env.upload_token(&area, None);
        assert!(!used_file(&env, &token).exists());
        let first = send(&env.core, &area, &token, png(60, 50)).await.unwrap();
        assert_eq!(first.repeated, None);
        let id = std::fs::read_to_string(used_file(&env, &token)).unwrap();
        assert_eq!(id, first.object.id.to_string());

        // The body is not read, and nothing is written.
        let files = env.files();
        env.break_storage(|op, _| match op {
            Op::Write | Op::Delete => Action::Fail,
            Op::Read => Action::Pass,
        });
        let credentials = Credentials {
            upload_token: Some(&token),
            ..Default::default()
        };
        for core in [env.core.clone(), env.restart(|_| {})] {
            let body = stream::poll_fn(|_| panic!("the body was read"));
            let again = core.upload(&area, &credentials, Some(5), body).await;
            let expected = Uploaded {
                repeated: Some(Unread {
                    max_size: match media {
                        MediaType::Files => MAX_FILE,
                        MediaType::Images => MAX_IMAGE,
                    },
                    idle_timeout: core.inner.limits.upload_idle_timeout,
                }),
                ..first.clone()
            };
            assert_eq!(again.unwrap(), expected);
        }
        env.repair_storage();
        assert_eq!(env.files(), files);
    }
}

#[tokio::test]
async fn reusable_tokens() {
    let env = Env::new();
    let area = area(USER, MediaType::Files);
    let upload = Upload {
        bucket: BUCKET.into(),
        scope: scope(area.tenant.as_ref()),
        media: area.media,
        max_size: None,
    };
    let token = env
        .signer
        .reusable_write_token(&upload, HOUR, at(NOW))
        .unwrap();
    let uploads = (0..5).map(|_| send(&env.core, &area, &token, b"text".into()));
    let ids: std::collections::HashSet<_> = join_all(uploads)
        .await
        .into_iter()
        .map(|uploaded| uploaded.unwrap().object.id)
        .collect();
    assert_eq!(ids.len(), 5);
    assert!(!env.dir.path().join("moxyd_used").exists());

    // Each kind needs its own right.
    for (op, once, many) in [
        (Operation::Write, true, false),
        (Operation::WriteMany, false, true),
    ] {
        let core = env.restart(|config| config.issuers[0].allow[0].ops = vec![op]);
        let unused = env.upload_token(&area, None);
        for (token, allowed) in [(&unused, once), (&token, many)] {
            let result = send(&core, &area, token, b"text".into()).await;
            match allowed {
                true => assert!(result.is_ok(), "{op:?}"),
                false => assert!(matches!(result, Err(Error::Forbidden)), "{op:?}"),
            }
        }
    }
}

/// A failed upload does not cost the token.
#[tokio::test]
async fn after_a_broken_connection() {
    let env = Env::new();
    for media in [MediaType::Files, MediaType::Images] {
        let area = area(USER, media);
        let token = env.upload_token(&area, None);
        let credentials = Credentials {
            upload_token: Some(&token),
            ..Default::default()
        };
        let start = Bytes::from(png(50, 50)[..100].to_vec());
        let broken = stream::iter([Ok(start), Err("connection reset".into())]);
        let result = env.core.upload(&area, &credentials, None, broken).await;
        assert!(matches!(result, Err(Error::Input(_))));

        env.break_storage(|op, part| match (op, part) {
            (Op::Write, Some(Part::Orig)) => Action::Fail,
            _ => Action::Pass,
        });
        let result = send(&env.core, &area, &token, png(50, 50)).await;
        assert!(matches!(result, Err(Error::Storage(_))));
        env.repair_storage();
        assert!(!used_file(&env, &token).exists());

        let uploaded = send(&env.core, &area, &token, png(50, 50)).await.unwrap();
        assert_eq!(uploaded.repeated, None);
    }
}

#[tokio::test]
async fn many_at_once_leave_one_object() {
    for media in [MediaType::Files, MediaType::Images] {
        let env = Env::new();
        let area = area(USER, media);
        let token = env.upload_token(&area, None);
        env.break_storage(|op, _| match op {
            Op::Write => Action::Wait(ms(50)),
            _ => Action::Pass,
        });
        let uploads = (0..20).map(|_| send(&env.core, &area, &token, png(50, 50)));
        let results = join_all(uploads).await;
        let stored: Vec<_> = results.iter().flatten().collect();
        assert_eq!(stored.len(), 1);
        let busy = |result: &Result<_>| matches!(result, Err(Error::Busy));
        assert_eq!(results.iter().filter(|r| busy(r)).count(), 19);
        assert_eq!(count_objects(&env), 1);

        let again = send(&env.core, &area, &token, png(50, 50)).await.unwrap();
        assert_eq!(again.object, stored[0].object);
    }
}

fn count_objects(env: &Env) -> usize {
    let files = env.files();
    let count = |name: &str| files.iter().filter(|file| *file == name).count();
    assert_eq!(count("_orig"), count("_meta"), "{files:?}");
    count("_meta")
}

/// Two processes do not know of each other, so only the storage decides.
#[tokio::test]
async fn two_processes() {
    for media in [MediaType::Files, MediaType::Images] {
        let env = Env::new();
        let other = env.restart(|_| {});
        let area = area(USER, media);
        let token = env.upload_token(&area, None);
        for core in [&env.core, &other] {
            // Both have looked for the token before one of them uses it. The
            // answer of the winner comes only a moment later.
            internals::faults(core).set(|op, part| match (op, part) {
                (Op::Write, Some(Part::Orig)) => Action::Wait(ms(200)),
                (Op::Write, Some(Part::Meta)) => Action::Wait(ms(300)),
                _ => Action::Pass,
            });
        }
        let results = futures::future::join(
            send(&env.core, &area, &token, png(50, 50)),
            send(&other, &area, &token, png(50, 50)),
        )
        .await;
        let (a, b) = (results.0.unwrap(), results.1.unwrap());
        assert_eq!(a.object, b.object);
        assert!(a.repeated.is_some() != b.repeated.is_some());
        assert_eq!(count_objects(&env), 1);
    }
}

/// The token is used, but there is no answer.
#[tokio::test]
async fn after_a_crash() {
    let env = Env::new();
    let area = area(USER, MediaType::Files);
    let id = "01a2a995-da60-7000-8000-000000000001";
    for content in ["", id] {
        let token = env.upload_token(&area, None);
        let file = used_file(&env, &token);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(&file, content).unwrap();
        let result = send(&env.core, &area, &token, b"text".into()).await;
        assert!(matches!(result, Err(Error::AlreadyUsed)), "{content:?}");
        assert_eq!(std::fs::read_to_string(&file).unwrap(), content);
    }
    assert_eq!(count_objects(&env), 0);

    // The same if only `_meta` could not be written.
    let token = env.upload_token(&area, None);
    env.break_storage(|op, part| match (op, part) {
        (Op::Write, Some(Part::Meta)) => Action::Fail,
        _ => Action::Pass,
    });
    let result = send(&env.core, &area, &token, b"text".into()).await;
    assert!(matches!(result, Err(Error::Storage(_))));
    env.repair_storage();
    let result = send(&env.core, &area, &token, b"text".into()).await;
    assert!(matches!(result, Err(Error::AlreadyUsed)));
    assert_eq!(count_objects(&env), 0);
}
