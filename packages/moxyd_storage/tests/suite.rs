//! The same suite for every backend. The filesystem always runs, S3 runs when
//! `MOXYD_TEST_S3_ENDPOINT` points to a server with an existing bucket:
//!
//! ```sh
//! MOXYD_TEST_S3_ENDPOINT=http://localhost:9000 \
//! MOXYD_TEST_S3_BUCKET=test \
//! MOXYD_TEST_S3_ACCESS_KEY=... MOXYD_TEST_S3_SECRET_KEY=... cargo test
//! ```

use std::{collections::HashMap, env, future::Future, io, ops::RangeBounds, path::PathBuf};

use bytes::Bytes;
use futures::{StreamExt, TryStreamExt, future::join_all, stream};
use moxyd_storage::{
    BackendConfig, BoxError, BucketConfig, EncryptionConfig, EncryptionKey, Error, FsConfig,
    MediaType, ObjectId, ObjectKey, Part, S3Config, SecretKey, Storage, StorageConfig, Tenant,
    TokenName, TokenUse,
};
use opendal::{Operator, services};
use rand::{Rng, RngExt};
use tempfile::TempDir;
use tokio::{net::TcpListener, time::Instant};
use uuid::Uuid;

const CHUNK: usize = 65536;
const SEALED: usize = CHUNK + 16;
const HEADER: usize = 41;
const MIB: usize = 1024 * 1024;

/// Unencrypted, encrypted, and encrypted with `allow_plaintext`.
const PLAIN: &str = "plain";
const SECRET: &str = "secret";
const MIXED: &str = "mixed";

struct Env {
    backend: BackendConfig,
    storage: Storage,
    /// Direct access to stored bytes, rooted at the storage prefix.
    raw: Operator,
    _dir: Option<TempDir>,
}

fn keys(active_key: u32, keys: &[(u32, u8)]) -> EncryptionConfig {
    EncryptionConfig {
        active_key,
        keys: keys
            .iter()
            .map(|&(id, byte)| EncryptionKey {
                id,
                key: SecretKey::new([byte; 32]),
            })
            .collect(),
    }
}

fn config(backend: BackendConfig, encryption: Option<EncryptionConfig>) -> StorageConfig {
    let bucket = |encryption, allow_plaintext| BucketConfig {
        storage: "main".into(),
        encryption,
        allow_plaintext,
    };
    StorageConfig {
        storages: HashMap::from([("main".into(), backend)]),
        encryption,
        buckets: HashMap::from([
            (PLAIN.into(), bucket(false, false)),
            (SECRET.into(), bucket(true, false)),
            (MIXED.into(), bucket(true, true)),
        ]),
    }
}

impl Env {
    fn new(backend: BackendConfig, raw: Operator, dir: Option<TempDir>) -> Self {
        Self {
            storage: Storage::new(config(backend.clone(), Some(keys(1, &[(1, 1)])))).unwrap(),
            backend,
            raw,
            _dir: dir,
        }
    }

    fn fs() -> Self {
        let dir = TempDir::new().unwrap();
        let root = dir.path().join("prod");
        let raw = Operator::new(services::Fs::default().root(root.to_str().unwrap())).unwrap();
        let backend = BackendConfig::Fs(FsConfig {
            path: dir.path().into(),
            prefix: Some("prod".into()),
        });
        Self::new(backend, raw, Some(dir))
    }

    fn s3() -> Option<Self> {
        let var = |name: &str| env::var(format!("MOXYD_TEST_S3_{name}"));
        let endpoint = var("ENDPOINT").ok()?;
        let config = S3Config {
            endpoint: Some(endpoint.clone()),
            region: None,
            bucket: var("BUCKET").unwrap(),
            access_key: var("ACCESS_KEY").unwrap(),
            secret_key: var("SECRET_KEY").unwrap(),
            prefix: Some(format!("test-{}", Uuid::now_v7())),
        };
        let raw = Operator::new(
            services::S3::default()
                .endpoint(&endpoint)
                .region("us-east-1")
                .bucket(&config.bucket)
                .access_key_id(&config.access_key)
                .secret_access_key(&config.secret_key)
                .root(config.prefix.as_ref().unwrap()),
        )
        .unwrap();
        Some(Self::new(BackendConfig::S3(config), raw, None))
    }

    fn with_keys(&self, encryption: EncryptionConfig) -> Storage {
        Storage::new(config(self.backend.clone(), Some(encryption))).unwrap()
    }

    async fn stored(&self, key: &ObjectKey) -> Vec<u8> {
        self.raw.read(&raw_path(key)).await.unwrap().to_vec()
    }

    async fn store(&self, key: &ObjectKey, bytes: Vec<u8>) {
        self.raw.write(&raw_path(key), bytes).await.unwrap();
    }

    async fn files(&self) -> Vec<String> {
        let entries = self.raw.list_with("").recursive(true).await.unwrap();
        entries
            .into_iter()
            .filter(|entry| entry.metadata().is_file())
            .map(|entry| entry.path().to_owned())
            .collect()
    }
}

/// Runs a test on every available backend.
async fn each<F: Future<Output = ()>>(test: impl Fn(Env) -> F) {
    test(Env::fs()).await;
    match Env::s3() {
        Some(env) => test(env).await,
        None => eprintln!("MOXYD_TEST_S3_ENDPOINT is not set, S3 is skipped"),
    }
}

fn object(bucket: &str) -> ObjectId {
    ObjectId {
        bucket: bucket.into(),
        tenant: Some(Tenant {
            name: "users".into(),
            value: Some("123".into()),
        }),
        media: MediaType::Images,
        id: Uuid::now_v7(),
    }
}

fn part(object: &ObjectId, part: Part) -> ObjectKey {
    ObjectKey {
        object: object.clone(),
        part,
    }
}

fn orig(bucket: &str) -> ObjectKey {
    part(&object(bucket), Part::Orig)
}

/// Written out independently of the crate. Only for the tenant of `object`.
fn raw_path(key: &ObjectKey) -> String {
    let id = key.object.id.to_string();
    let file = match &key.part {
        Part::Orig => "_orig",
        Part::Meta => "_meta",
        Part::Variant(name) => name,
    };
    format!(
        "moxyd_data/{}/users/_images/{}/{}/{}/{}/{id}/123/{file}",
        key.object.bucket,
        &id[0..2],
        &id[2..4],
        &id[4..6],
        &id[6..8],
    )
}

fn random(size: usize) -> Vec<u8> {
    let mut data = vec![0; size];
    rand::rng().fill_bytes(&mut data);
    data
}

type Item = Result<Bytes, BoxError>;

/// Splits data at random points, with an occasional empty piece.
fn pieces(data: &[u8]) -> Vec<Item> {
    let mut rng = rand::rng();
    let mut data = Bytes::copy_from_slice(data);
    let mut pieces = vec![Ok(Bytes::new())];
    while !data.is_empty() {
        let max = [3, 1000, 200_000][rng.random_range(0..3)];
        pieces.push(Ok(data.split_to(rng.random_range(0..=max).min(data.len()))));
    }
    pieces
}

async fn write(storage: &Storage, key: &ObjectKey, data: &[u8]) -> Result<u64, Error> {
    storage.write(key, stream::iter(pieces(data))).await
}

async fn read(
    storage: &Storage,
    key: &ObjectKey,
    range: impl RangeBounds<u64>,
) -> Result<Vec<u8>, Error> {
    let object = storage.read(key, range).await?;
    let len = object.range.end - object.range.start;
    let data = object
        .body
        .try_fold(Vec::new(), |mut all, bytes| async move {
            all.extend_from_slice(&bytes);
            Ok(all)
        })
        .await?;
    assert_eq!(data.len() as u64, len);
    Ok(data)
}

#[tokio::test]
async fn round_trip() {
    each(|env| async move {
        for bucket in [PLAIN, SECRET] {
            for size in [
                0,
                1,
                3,
                4,
                5,
                CHUNK - 1,
                CHUNK,
                CHUNK + 1,
                2 * CHUNK,
                // More than two S3 parts.
                17 * MIB + 123,
            ] {
                let key = orig(bucket);
                let data = random(size);

                let written = write(&env.storage, &key, &data).await.unwrap();
                assert_eq!(written, size as u64);
                let object = env.storage.read(&key, ..).await.unwrap();
                assert_eq!((object.size, object.range), (written, 0..written));
                assert!(
                    read(&env.storage, &key, ..).await.unwrap() == data,
                    "{bucket}, {size}"
                );

                let stored = env.stored(&key).await;
                if bucket == PLAIN {
                    assert!(stored == data);
                } else {
                    assert_eq!(
                        stored.len(),
                        HEADER + size + 16 * size.div_ceil(CHUNK).max(1)
                    );
                    assert!(stored.starts_with(b"MOXY\x01\0\0\0\x01"));
                }
            }
        }
    })
    .await;
}

#[tokio::test]
async fn every_write_has_its_own_salt() {
    each(|env| async move {
        let key = orig(SECRET);
        write(&env.storage, &key, b"same").await.unwrap();
        let first = env.stored(&key).await;
        write(&env.storage, &key, b"same").await.unwrap();
        let second = env.stored(&key).await;

        assert_ne!(first[9..HEADER], second[9..HEADER]);
        assert_ne!(first[HEADER..], second[HEADER..]);
    })
    .await;
}

#[tokio::test]
async fn ranges() {
    each(|env| async move {
        let size = 3 * CHUNK + 777;
        let data = random(size);
        let edges = [
            0,
            1,
            40,
            41,
            42,
            CHUNK - 1,
            CHUNK,
            CHUNK + 1,
            2 * CHUNK,
            3 * CHUNK,
            size - 1,
            size,
        ];
        let mut ranges = Vec::new();
        for start in edges {
            ranges.extend(edges.map(|end| (start, end)));
        }
        for _ in 0..100 {
            let mut rng = rand::rng();
            let start = rng.random_range(0..size);
            ranges.push((start, rng.random_range(start..size + 1000)));
        }

        // The last bucket holds an encrypted file while encryption is off.
        let moved = orig(SECRET);
        write(&env.storage, &moved, &data).await.unwrap();
        let mut decrypted_in_plain = moved.clone();
        decrypted_in_plain.object.bucket = PLAIN.into();
        env.store(&decrypted_in_plain, env.stored(&moved).await)
            .await;
        // And this one holds an unencrypted file while encryption is on.
        let plain_in_mixed = orig(MIXED);
        env.store(&plain_in_mixed, data.clone()).await;
        let plain = orig(PLAIN);
        write(&env.storage, &plain, &data).await.unwrap();

        for key in [&plain, &moved, &decrypted_in_plain, &plain_in_mixed] {
            for &(start, end) in &ranges {
                let result = read(&env.storage, key, start as u64..end as u64).await;
                if start >= size {
                    assert!(
                        matches!(result, Err(Error::RangeNotSatisfiable { size: s }) if s == size as u64)
                    );
                } else {
                    let end = end.min(size).max(start);
                    assert!(
                        result.unwrap() == data[start..end],
                        "{} {start}..{end}",
                        key.object.bucket
                    );
                }
            }

            let tail = read(&env.storage, key, 5..).await.unwrap();
            assert!(tail == data[5..]);
            let inclusive = read(&env.storage, key, ..=9).await.unwrap();
            assert!(inclusive == data[..10]);
            let max = read(&env.storage, key, 1..=u64::MAX).await.unwrap();
            assert!(max == data[1..]);
        }
    })
    .await;
}

#[tokio::test]
async fn empty_file_ranges() {
    each(|env| async move {
        for bucket in [PLAIN, SECRET] {
            let key = orig(bucket);
            write(&env.storage, &key, b"").await.unwrap();

            assert!(read(&env.storage, &key, ..).await.unwrap().is_empty());
            for range in [0..1, 1..2] {
                assert!(matches!(
                    read(&env.storage, &key, range).await,
                    Err(Error::RangeNotSatisfiable { size: 0 })
                ));
            }
        }
    })
    .await;
}

#[tokio::test]
async fn tampering() {
    each(|env| async move {
        let key = orig(SECRET);
        let data = random(2 * CHUNK + 100);
        write(&env.storage, &key, &data).await.unwrap();
        let good = env.stored(&key).await;

        let flips = [
            ("salt", 9),
            ("salt end", HEADER - 1),
            ("first chunk", HEADER),
            ("first tag", HEADER + CHUNK),
            ("second chunk", HEADER + SEALED + 5),
            ("last chunk", HEADER + 2 * SEALED),
            ("last tag", good.len() - 1),
        ];
        for (name, position) in flips {
            let mut bad = good.clone();
            bad[position] ^= 1;
            env.store(&key, bad).await;
            let result = read(&env.storage, &key, ..).await;
            assert!(matches!(result, Err(Error::Corrupted(_))), "{name}");
        }

        let mut newer_version = good.clone();
        newer_version[4] = 2;
        env.store(&key, newer_version).await;
        assert!(matches!(
            env.storage.read(&key, ..).await,
            Err(Error::UnsupportedVersion { version: 2 })
        ));

        let mut unknown_key = good.clone();
        unknown_key[8] = 9;
        env.store(&key, unknown_key).await;
        assert!(matches!(
            env.storage.read(&key, ..).await,
            Err(Error::UnknownEncryptionKey { key_id: 9 })
        ));

        let mut no_magic = good.clone();
        no_magic[0] = b'X';
        env.store(&key, no_magic).await;
        assert!(matches!(
            env.storage.read(&key, ..).await,
            Err(Error::UnexpectedPlaintext)
        ));

        for len in [
            4,
            HEADER - 1,
            HEADER,
            HEADER + 15,
            HEADER + 16,
            HEADER + 100,
            HEADER + SEALED,
            HEADER + SEALED + 16,
            HEADER + 2 * SEALED,
            good.len() - 1,
        ] {
            env.store(&key, good[..len].to_vec()).await;
            let result = read(&env.storage, &key, ..).await;
            assert!(matches!(result, Err(Error::Corrupted(_))), "length {len}");
        }

        let mut extended = good.clone();
        extended.extend_from_slice(&[0; 20]);
        env.store(&key, extended).await;
        assert!(read(&env.storage, &key, ..).await.is_err());

        let mut swapped = good.clone();
        let (left, right) = swapped[HEADER..].split_at_mut(SEALED);
        left.swap_with_slice(&mut right[..SEALED]);
        env.store(&key, swapped).await;
        assert!(matches!(
            read(&env.storage, &key, ..).await,
            Err(Error::Corrupted(_))
        ));

        let mut other_id = key.clone();
        other_id.object.id = Uuid::now_v7();
        let other_parts = [
            part(&key.object, Part::Meta),
            part(&key.object, Part::Variant("small_1.webp".into())),
        ];
        for other in other_parts.iter().chain([&other_id]) {
            env.store(other, good.clone()).await;
            assert!(matches!(
                env.storage.read(other, ..).await,
                Err(Error::Corrupted(_))
            ));
        }

        env.store(&key, good).await;
        assert!(read(&env.storage, &key, ..).await.unwrap() == data);
    })
    .await;
}

#[tokio::test]
async fn late_damage_is_an_error_in_the_body() {
    each(|env| async move {
        let key = orig(SECRET);
        write(&env.storage, &key, &random(3 * CHUNK)).await.unwrap();
        let mut bad = env.stored(&key).await;
        bad[HEADER + SEALED] ^= 1;
        env.store(&key, bad).await;

        let mut body = env.storage.read(&key, ..).await.unwrap().body;
        assert_eq!(body.next().await.unwrap().unwrap().len(), CHUNK);
        assert!(matches!(body.next().await, Some(Err(Error::Corrupted(_)))));
        assert!(body.next().await.is_none());

        // The other chunks are still readable.
        assert!(read(&env.storage, &key, ..10).await.is_ok());
        assert!(read(&env.storage, &key, 2 * CHUNK as u64..).await.is_ok());
    })
    .await;
}

/// The fixture was made by a separate implementation of the format. If this
/// fails, existing archives have become unreadable.
#[tokio::test]
async fn format_is_stable() {
    each(|env| async move {
        let storage = env.with_keys(EncryptionConfig {
            active_key: 7,
            keys: vec![EncryptionKey {
                id: 7,
                key: SecretKey::new((0..32).collect::<Vec<u8>>()),
            }],
        });
        let mut key = orig(SECRET);
        key.object.id = "01a2a995-da60-7abc-8def-0123456789ab".parse().unwrap();
        env.store(&key, include_bytes!("fixtures/encrypted_v1.bin").to_vec())
            .await;

        let expected: Vec<u8> = (0..CHUNK + 10).map(|i| (i % 251) as u8).collect();
        assert!(read(&storage, &key, ..).await.unwrap() == expected);
    })
    .await;
}

#[tokio::test]
async fn key_rotation() {
    each(|env| async move {
        let old = orig(SECRET);
        write(&env.storage, &old, b"old").await.unwrap();

        let rotated = env.with_keys(keys(2, &[(1, 1), (2, 2)]));
        let new = orig(SECRET);
        write(&rotated, &new, b"new").await.unwrap();

        assert_eq!(read(&rotated, &old, ..).await.unwrap(), b"old");
        assert_eq!(read(&rotated, &new, ..).await.unwrap(), b"new");
        assert!(matches!(
            env.storage.read(&new, ..).await,
            Err(Error::UnknownEncryptionKey { key_id: 2 })
        ));

        let wrong_key = env.with_keys(keys(1, &[(1, 99)]));
        assert!(matches!(
            wrong_key.read(&old, ..).await,
            Err(Error::Corrupted(_))
        ));
    })
    .await;
}

#[tokio::test]
async fn unencrypted_file_in_encrypted_bucket() {
    each(|env| async move {
        for data in [&b""[..], b"hi", &[7; 100]] {
            let strict = orig(SECRET);
            env.store(&strict, data.to_vec()).await;
            assert!(matches!(
                env.storage.read(&strict, ..).await,
                Err(Error::UnexpectedPlaintext)
            ));

            let mixed = orig(MIXED);
            env.store(&mixed, data.to_vec()).await;
            assert_eq!(read(&env.storage, &mixed, ..).await.unwrap(), data);
        }

        let key = orig(MIXED);
        write(&env.storage, &key, b"new").await.unwrap();
        assert!(env.stored(&key).await.starts_with(b"MOXY"));
        assert_eq!(read(&env.storage, &key, ..).await.unwrap(), b"new");
    })
    .await;
}

#[tokio::test]
async fn reserved_content() {
    each(|env| async move {
        let split = [&b"M"[..], b"", b"OX", b"Y and more"];
        let body = || stream::iter(split.map(|bytes| Ok(Bytes::from_static(bytes))));

        let result = env.storage.write(&orig(PLAIN), body()).await;
        assert!(matches!(result, Err(Error::ReservedContent)));
        assert!(env.files().await.is_empty());

        let key = orig(PLAIN);
        write(&env.storage, &key, b"MOX").await.unwrap();
        assert_eq!(read(&env.storage, &key, ..).await.unwrap(), b"MOX");

        let key = orig(SECRET);
        env.storage.write(&key, body()).await.unwrap();
        assert_eq!(
            read(&env.storage, &key, ..).await.unwrap(),
            b"MOXY and more"
        );
    })
    .await;
}

#[tokio::test]
async fn failed_input_leaves_nothing() {
    each(|env| async move {
        for bucket in [PLAIN, SECRET] {
            // Nothing sent yet, one part, several S3 parts.
            for size in [0, 100, 20 * MIB] {
                let failing = || {
                    stream::iter([
                        Ok(Bytes::from(vec![1; size])),
                        Err(io::Error::other("too large").into()),
                    ])
                };
                let key = orig(bucket);

                match env.storage.write(&key, failing()).await {
                    Err(Error::Body(err)) => assert_eq!(err.to_string(), "too large"),
                    other => panic!("{other:?}"),
                }
                assert!(matches!(
                    env.storage.read(&key, ..).await,
                    Err(Error::NotFound)
                ));
                assert!(env.files().await.is_empty());

                // An existing file survives a failed replacement.
                write(&env.storage, &key, b"first").await.unwrap();
                env.storage.write(&key, failing()).await.unwrap_err();
                assert_eq!(read(&env.storage, &key, ..).await.unwrap(), b"first");
                env.storage.delete(&key.object).await.unwrap();
            }
        }

        if let Some(dir) = &env._dir {
            let tmp = dir.path().join("moxyd_tmp");
            assert_eq!(tmp.read_dir().unwrap().count(), 0);
        }
    })
    .await;
}

#[tokio::test]
async fn delete() {
    each(|env| async move {
        let target = object(SECRET);
        let mut other_value = target.clone();
        other_value.tenant.as_mut().unwrap().value = Some("1234".into());
        let neighbours = [
            part(&object(SECRET), Part::Orig),
            part(&other_value, Part::Orig),
        ];
        let parts = [
            Part::Orig,
            Part::Meta,
            Part::Variant("small_1.webp".into()),
            Part::Variant("old_2.jpeg".into()),
        ]
        .map(|p| part(&target, p));
        for key in parts.iter().chain(&neighbours) {
            write(&env.storage, key, b"data").await.unwrap();
        }

        for _ in 0..2 {
            env.storage.delete(&target).await.unwrap();
            for key in &parts {
                assert!(matches!(
                    env.storage.read(key, ..).await,
                    Err(Error::NotFound)
                ));
            }
            for key in &neighbours {
                assert_eq!(read(&env.storage, key, ..).await.unwrap(), b"data");
            }
        }
        env.storage.delete(&object(SECRET)).await.unwrap();
    })
    .await;
}

#[tokio::test]
async fn objects() {
    each(|env| async move {
        let list = async |bucket: &str, tenant: Option<&str>| {
            let objects = env.storage.objects(bucket, tenant).unwrap();
            let mut objects: Vec<ObjectId> = objects.try_collect().await.unwrap();
            objects.sort_by_key(|object| object.id);
            objects
        };
        assert_eq!(list(SECRET, None).await, []);

        let user = object(SECRET);
        let mut no_tenant = object(SECRET);
        no_tenant.tenant = None;
        no_tenant.media = MediaType::Files;
        // Starts like the name of the other one.
        let mut similar = object(SECRET);
        similar.tenant = Some(Tenant {
            name: "users-old".into(),
            value: None,
        });
        let unfinished = object(SECRET);
        for object in [&user, &no_tenant, &similar, &object(PLAIN)] {
            for part in [Part::Orig, Part::Variant("small_1.webp".into()), Part::Meta] {
                let key = ObjectKey {
                    object: object.clone(),
                    part,
                };
                write(&env.storage, &key, b"data").await.unwrap();
            }
        }
        write(&env.storage, &part(&unfinished, Part::Orig), b"data")
            .await
            .unwrap();
        let foreign = raw_path(&part(&user, Part::Meta)).replace("/123/", "/a b/");
        env.raw.write(&foreign, "data").await.unwrap();

        assert_eq!(
            list(SECRET, None).await,
            [user.clone(), no_tenant, similar.clone()]
        );
        assert_eq!(list(SECRET, Some("users")).await, [user]);
        assert_eq!(list(SECRET, Some("users-old")).await, [similar]);
        assert_eq!(list(SECRET, Some("unknown")).await, []);

        for (bucket, tenant) in [("unknown", None), (SECRET, Some("../users"))] {
            assert!(env.storage.objects(bucket, tenant).is_err());
        }
    })
    .await;
}

#[tokio::test]
async fn delete_removes_empty_folders() {
    let env = Env::fs();
    let key = orig(PLAIN);
    write(&env.storage, &key, b"data").await.unwrap();
    let root = env._dir.as_ref().unwrap().path().join("prod");
    let value_dir = root.join(raw_path(&key)).parent().unwrap().to_owned();
    let uuid_dir = value_dir.parent().unwrap();
    assert!(value_dir.exists());

    env.storage.delete(&key.object).await.unwrap();

    assert!(!uuid_dir.exists());
    assert!(uuid_dir.parent().unwrap().exists());
}

#[tokio::test]
async fn errors_before_storage() {
    let env = Env::fs();
    let unknown = orig("other");
    let mut invalid = orig(PLAIN);
    invalid.object.tenant.as_mut().unwrap().value = Some("..".into());

    macro_rules! check {
        ($key:expr, $error:pat) => {
            assert!(matches!(write(&env.storage, $key, b"").await, Err($error)));
            assert!(matches!(env.storage.read($key, ..).await, Err($error)));
            assert!(matches!(
                env.storage.delete(&$key.object).await,
                Err($error)
            ));
        };
    }
    check!(&unknown, Error::UnknownBucket);
    check!(&invalid, Error::InvalidKey(_));
}

#[test]
fn invalid_configs() {
    let dir = TempDir::new().unwrap();
    let new = |encryption, change: fn(&mut StorageConfig)| {
        let backend = BackendConfig::Fs(FsConfig {
            path: dir.path().into(),
            prefix: None,
        });
        let mut config = config(backend, encryption);
        change(&mut config);
        Storage::new(config)
    };
    let good = || Some(keys(1, &[(1, 1)]));
    let short = EncryptionConfig {
        active_key: 1,
        keys: vec![EncryptionKey {
            id: 1,
            key: SecretKey::new([1; 31]),
        }],
    };

    new(good(), |_| ()).unwrap();
    new(None, |c| c.buckets.retain(|name, _| name == PLAIN)).unwrap();

    for (name, result) in [
        ("no keys", new(None, |_| ())),
        ("no active key", new(Some(keys(2, &[(1, 1)])), |_| ())),
        ("short key", new(Some(short), |_| ())),
        ("repeated id", new(Some(keys(1, &[(1, 1), (1, 2)])), |_| ())),
        (
            "unknown storage",
            new(good(), |c| {
                c.buckets.get_mut(PLAIN).unwrap().storage = "x".into()
            }),
        ),
        (
            "bucket name",
            new(good(), |c| {
                let bucket = c.buckets[PLAIN].clone();
                c.buckets.insert("Bad".into(), bucket);
            }),
        ),
    ] {
        assert!(matches!(result, Err(Error::InvalidConfig(_))), "{name}");
    }
}

#[test]
fn filesystem_root_must_exist() {
    let dir = TempDir::new().unwrap();
    let new = |path: PathBuf| {
        let backend = BackendConfig::Fs(FsConfig { path, prefix: None });
        Storage::new(config(backend, Some(keys(1, &[(1, 1)]))))
    };

    let missing = dir.path().join("missing");
    let err = new(missing.clone()).unwrap_err();
    assert!(err.to_string().contains("create it"), "{err}");
    assert!(!missing.exists());
    // Shown on purpose, see the spec of `moxyd_config`, section 6.
    assert!(err.to_string().contains(missing.to_str().unwrap()), "{err}");

    let file = dir.path().join("file");
    std::fs::write(&file, "").unwrap();
    assert!(matches!(new(file), Err(Error::InvalidConfig(_))));
    assert!(matches!(new("".into()), Err(Error::InvalidConfig(_))));
}

/// Not on macOS, which has no such file names.
#[cfg(target_os = "linux")]
#[test]
fn filesystem_root_must_be_utf8() {
    use std::{ffi::OsStr, os::unix::ffi::OsStrExt};

    let dir = TempDir::new().unwrap();
    let path = dir.path().join(OsStr::from_bytes(b"bad-\xff"));
    std::fs::create_dir(&path).unwrap();

    let backend = BackendConfig::Fs(FsConfig { path, prefix: None });
    let err = Storage::new(config(backend, Some(keys(1, &[(1, 1)])))).unwrap_err();
    assert!(err.to_string().contains("UTF-8"), "{err}");
}

#[tokio::test]
async fn check() {
    each(|env| async move {
        // Both with nothing under the prefix and with a file.
        env.storage.check().await.unwrap();
        write(&env.storage, &orig(PLAIN), b"data").await.unwrap();
        env.storage.check().await.unwrap();

        if let BackendConfig::S3(s3) = &env.backend {
            let mut s3 = s3.clone();
            s3.bucket = "no-such-bucket".into();
            let wrong = Storage::new(config(BackendConfig::S3(s3), Some(keys(1, &[(1, 1)]))));
            assert!(matches!(
                wrong.unwrap().check().await,
                Err(Error::Unavailable { storage, .. }) if storage == "main"
            ));
        }
    })
    .await;
}

const KEY_1: &str = "moxyd_keys/1";

#[track_caller]
fn assert_wrong_key(result: Result<(), Error>, id: u32) {
    let err = result.unwrap_err();
    assert!(
        matches!(&err, Error::WrongEncryptionKey { key_id, .. } if *key_id == id),
        "{err:?}"
    );
    let text = format!("encryption key {id} is not the one that was used in this storage");
    assert!(err.to_string().contains(&text), "{err}");
}

#[tokio::test]
async fn wrong_encryption_key() {
    each(|env| async move {
        // A storage from before there were such files. `check` writes nothing.
        write(&env.storage, &orig(SECRET), b"data").await.unwrap();
        env.storage.check().await.unwrap();
        assert_eq!(env.files().await.len(), 1);

        for _ in 0..2 {
            env.storage.prepare().await.unwrap();
            env.storage.check().await.unwrap();
        }
        assert_eq!(env.files().await.len(), 2);
        assert!(!env.raw.read(KEY_1).await.unwrap().is_empty());

        let other = env.with_keys(keys(1, &[(1, 2)]));
        assert_wrong_key(other.check().await, 1);
        assert_wrong_key(other.prepare().await, 1);

        // A new key next to the old one. Only `prepare` remembers it.
        let rotated = env.with_keys(keys(2, &[(1, 1), (2, 2)]));
        rotated.check().await.unwrap();
        env.with_keys(keys(2, &[(1, 1), (2, 3)]))
            .check()
            .await
            .unwrap();
        rotated.prepare().await.unwrap();
        assert_wrong_key(env.with_keys(keys(1, &[(1, 1), (2, 3)])).check().await, 2);
        assert_wrong_key(env.with_keys(keys(2, &[(1, 2), (2, 2)])).check().await, 1);
        // The old key was removed from the config.
        env.with_keys(keys(2, &[(2, 2)])).prepare().await.unwrap();
    })
    .await;
}

#[tokio::test]
async fn many_starts_at_once() {
    each(|env| async move {
        for _ in 0..10 {
            env.raw.delete(KEY_1).await.unwrap();
            let start = |byte: u8| {
                let storage = env.with_keys(keys(1, &[(1, byte)]));
                async move { (byte, storage.prepare().await) }
            };
            let results = join_all((0..20).map(|n| start(n % 2))).await;

            let good: Vec<u8> = results
                .iter()
                .filter(|(_, result)| result.is_ok())
                .map(|(byte, _)| *byte)
                .collect();
            assert_eq!(good.len(), 10, "{results:?}");
            assert!(good.iter().all(|byte| *byte == good[0]), "{results:?}");
        }
    })
    .await;
}

#[tokio::test]
async fn unfinished_key_file() {
    each(|env| async move {
        env.raw.write(KEY_1, "").await.unwrap();
        env.storage.check().await.unwrap();
        assert!(env.raw.read(KEY_1).await.unwrap().is_empty());

        env.storage.prepare().await.unwrap();
        assert_wrong_key(env.with_keys(keys(1, &[(1, 2)])).check().await, 1);
    })
    .await;
}

#[tokio::test]
async fn no_key_files_without_encryption() {
    each(|env| async move {
        let mut config = config(env.backend.clone(), Some(keys(1, &[(1, 1)])));
        config.buckets.retain(|name, _| name == PLAIN);
        Storage::new(config).unwrap().prepare().await.unwrap();
        assert!(env.files().await.is_empty());
    })
    .await;
}

#[tokio::test]
async fn used_tokens() {
    each(|env| async move {
        let token = TokenName {
            day: 20_000,
            hash: [0xab; 32],
        };
        let path = format!("moxyd_used/20000/{}", "ab".repeat(32));
        let unused = env.storage.token_use(PLAIN, &token).await;
        assert_eq!(unused.unwrap(), TokenUse::Unused);

        let objects: Vec<_> = (0..50).map(|_| object(PLAIN)).collect();
        let uses = objects.iter().map(|object| async {
            let first = env.storage.use_token(object, &token).await.unwrap();
            first.then_some(object.id)
        });
        let winners: Vec<Uuid> = join_all(uses).await.into_iter().flatten().collect();
        assert_eq!(winners.len(), 1);

        // Another bucket of the same storage knows it too.
        for bucket in [PLAIN, SECRET] {
            let used = env.storage.token_use(bucket, &token).await;
            assert_eq!(used.unwrap(), TokenUse::By(winners[0]));
        }
        assert_eq!(env.files().await, std::slice::from_ref(&path));
        let next_day = TokenName {
            day: 20_001,
            ..token
        };
        let unused = env.storage.token_use(PLAIN, &next_day).await;
        assert_eq!(unused.unwrap(), TokenUse::Unused);

        for content in ["", "no id"] {
            env.raw.write(&path, content).await.unwrap();
            let used = env.storage.token_use(PLAIN, &token).await;
            assert_eq!(used.unwrap(), TokenUse::Unknown);
            assert!(!env.storage.use_token(&objects[0], &token).await.unwrap());
        }
        let unknown = env.storage.token_use("other", &token).await;
        assert!(matches!(unknown, Err(Error::UnknownBucket)));
    })
    .await;
}

/// A server that accepts connections and never answers. The clock is paused and
/// jumps to the next timer, so the real limits take no real time.
#[tokio::test(start_paused = true)]
async fn silent_server() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move {
        let mut connections = Vec::new();
        loop {
            connections.push(listener.accept().await.unwrap());
        }
    });
    let backend = BackendConfig::S3(S3Config {
        endpoint: Some(endpoint),
        region: None,
        bucket: "bucket".into(),
        access_key: "id".into(),
        secret_key: "secret".into(),
        prefix: None,
    });
    let storage = Storage::new(config(backend, Some(keys(1, &[(1, 1)])))).unwrap();
    let key = orig(PLAIN);

    let start = Instant::now();
    assert!(matches!(
        storage.check().await,
        Err(Error::Unavailable { .. })
    ));
    let check = start.elapsed();
    assert!((14..=16).contains(&check.as_secs()), "{check:?}");

    let start = Instant::now();
    let result = storage.read(&key, ..).await;
    assert!(matches!(result, Err(Error::Backend(_))));
    let read = start.elapsed();
    assert!((40..=60).contains(&read.as_secs()), "{read:?}");

    let start = Instant::now();
    let result = write(&storage, &key, b"data").await;
    assert!(matches!(result, Err(Error::Backend(_))));
    let write = start.elapsed();
    assert!((240..=260).contains(&write.as_secs()), "{write:?}");
}

/// The proxy runs these inside spawned tasks.
#[test]
fn futures_are_send() {
    fn send<T: Send>(value: T) -> T {
        value
    }
    fn shared<T: Clone + Send + Sync + 'static>(_: &T) {}

    let env = Env::fs();
    let key = orig(PLAIN);
    shared(&env.storage);
    drop(send(env.storage.write(&key, stream::empty())));
    drop(send(env.storage.read(&key, ..)));
    drop(send(env.storage.delete(&key.object)));
    drop(send(env.storage.check()));
}
