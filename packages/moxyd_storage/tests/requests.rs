//! Which requests a read sends to S3. The server here has one file under every
//! path, remembers the requests, and can fail.

use std::{
    collections::{HashMap, VecDeque},
    fs,
    path::Path,
    sync::{Arc, Mutex},
};

use bytes::Bytes;
use futures::{TryStreamExt, stream};
use moxyd_storage::{
    BackendConfig, BucketConfig, EncryptionConfig, EncryptionKey, Error, FileVersion, FsConfig,
    MediaType, ObjectId, ObjectKey, Part, Result, S3Config, SecretKey, Storage, StorageConfig,
};
use tempfile::TempDir;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
};
use uuid::Uuid;

/// Without and with encryption.
const BUCKETS: [&str; 2] = ["plain", "secret"];
const SIZE: usize = 200_000;

enum Fault {
    Status(&'static str),
    /// Closes the connection after so many bytes of the body.
    Cut(usize),
}

#[derive(Default)]
struct State {
    /// The content and the version of the file.
    file: Option<(Vec<u8>, u32)>,
    /// Takes the place of `file` after the first request.
    next: Option<(Vec<u8>, u32)>,
    /// One per request, from the first one on.
    faults: VecDeque<Fault>,
    /// Such as `GET bytes=5-9 "1"`: method, `Range` and `If-Match`.
    requests: Vec<String>,
}

struct Server {
    storage: Storage,
    state: Arc<Mutex<State>>,
}

impl Server {
    async fn start(state: State) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = format!("http://{}", listener.local_addr().unwrap());
        let state = Arc::new(Mutex::new(state));
        let shared = state.clone();
        tokio::spawn(async move {
            loop {
                let (connection, _) = listener.accept().await.unwrap();
                tokio::spawn(answer(connection, shared.clone()));
            }
        });
        let storage = storage(BackendConfig::S3(S3Config {
            endpoint: Some(endpoint),
            region: None,
            bucket: "bucket".into(),
            access_key: "id".into(),
            secret_key: "secret".into(),
            prefix: None,
        }));
        Self { storage, state }
    }

    async fn with_file(content: Vec<u8>) -> Self {
        Self::start(State {
            file: Some((content, 1)),
            ..State::default()
        })
        .await
    }

    fn requests(&self) -> Vec<String> {
        self.state.lock().unwrap().requests.clone()
    }
}

async fn answer(mut connection: TcpStream, state: Arc<Mutex<State>>) {
    let mut head = Vec::new();
    while !head.ends_with(b"\r\n\r\n") {
        head.push(connection.read_u8().await.unwrap());
    }
    let head = String::from_utf8(head).unwrap();
    let method = head.split(' ').next().unwrap();
    let header = |name: &str| {
        head.lines()
            .filter_map(|line| line.split_once(": "))
            .find(|(found, _)| found.eq_ignore_ascii_case(name))
            .map(|(_, value)| value)
    };
    let (range, version) = (header("range"), header("if-match"));

    let (response, body) = {
        let mut state = state.lock().unwrap();
        let request = [Some(method), range, version].into_iter().flatten();
        state.requests.push(request.collect::<Vec<_>>().join(" "));

        let fault = state.faults.pop_front();
        let file = state.file.clone();
        if let Some(next) = state.next.take() {
            state.file = Some(next);
        }
        respond(file, fault, range, version)
    };
    connection.write_all(response.as_bytes()).await.unwrap();
    if method != "HEAD" {
        connection.write_all(&body).await.unwrap();
    }
}

fn respond(
    file: Option<(Vec<u8>, u32)>,
    fault: Option<Fault>,
    range: Option<&str>,
    version: Option<&str>,
) -> (String, Vec<u8>) {
    let refuse = |status: &str| {
        let response = format!("HTTP/1.1 {status}\r\nContent-Length: 0\r\n\r\n");
        (response, Vec::new())
    };
    if let Some(Fault::Status(status)) = fault {
        return refuse(status);
    }
    let Some((mut body, number)) = file else {
        return refuse("404 Not Found");
    };
    let etag = format!("\"{number}\"");
    if version.is_some_and(|version| version != etag) {
        return refuse("412 Precondition Failed");
    }

    let size = body.len();
    let status = match range {
        None => "200 OK".to_owned(),
        Some(range) => {
            let (start, end) = range["bytes=".len()..].split_once('-').unwrap();
            let start: usize = start.parse().unwrap();
            let end = end.parse().map_or(size, |last: usize| size.min(last + 1));
            if start >= size {
                return refuse("416 Range Not Satisfiable");
            }
            body = body[start..end].to_vec();
            format!(
                "206 Partial Content\r\nContent-Range: bytes {start}-{}/{size}",
                end - 1
            )
        }
    };
    let response = format!(
        "HTTP/1.1 {status}\r\nContent-Length: {}\r\nETag: {etag}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    if let Some(Fault::Cut(len)) = fault {
        body.truncate(len);
    }
    (response, body)
}

fn storage(backend: BackendConfig) -> Storage {
    let bucket = |name: &str| BucketConfig {
        storage: "main".into(),
        encryption: name == "secret",
        allow_plaintext: false,
    };
    Storage::new(StorageConfig {
        storages: HashMap::from([("main".into(), backend)]),
        encryption: Some(EncryptionConfig {
            active_key: 1,
            keys: vec![EncryptionKey {
                id: 1,
                key: SecretKey::new([1; 32]),
            }],
        }),
        buckets: BUCKETS.map(|name| (name.into(), bucket(name))).into(),
    })
    .unwrap()
}

fn key(bucket: &str) -> ObjectKey {
    ObjectKey {
        object: ObjectId {
            bucket: bucket.into(),
            tenant: None,
            media: MediaType::Files,
            id: Uuid::now_v7(),
        },
        part: Part::Orig,
    }
}

/// What a storage keeps for this content.
async fn stored(key: &ObjectKey, content: &[u8]) -> Vec<u8> {
    fn only_file(dir: &Path) -> Vec<u8> {
        let path = fs::read_dir(dir).unwrap().next().unwrap().unwrap().path();
        match path.is_dir() {
            true => only_file(&path),
            false => fs::read(path).unwrap(),
        }
    }

    let dir = TempDir::new().unwrap();
    let storage = storage(BackendConfig::Fs(FsConfig {
        path: dir.path().into(),
        prefix: None,
    }));
    let body = stream::iter([Ok(Bytes::copy_from_slice(content))]);
    storage.write(key, body).await.unwrap();
    only_file(&dir.path().join("moxyd_data"))
}

fn content(size: usize) -> Vec<u8> {
    (0..size).map(|index| (index % 251) as u8).collect()
}

async fn read(server: &Server, key: &ObjectKey) -> Result<Vec<u8>> {
    let file = server.storage.read(key, ..).await?;
    let body: Vec<Bytes> = file.body.try_collect().await?;
    assert_eq!(body.iter().map(Bytes::len).sum::<usize>() as u64, file.size);
    Ok(body.concat())
}

#[tokio::test]
async fn a_whole_file_takes_one_request() {
    for bucket in BUCKETS {
        for size in [0, 1, 100, SIZE] {
            let (key, content) = (key(bucket), content(size));
            let server = Server::with_file(stored(&key, &content).await).await;
            assert!(read(&server, &key).await.unwrap() == content);
            assert_eq!(server.requests(), ["GET"], "{bucket}, {size} bytes");
        }

        let server = Server::start(State::default()).await;
        let missing = server.storage.read(&key(bucket), ..).await;
        assert!(matches!(missing, Err(Error::NotFound)));
        assert_eq!(server.requests(), ["GET"]);
    }
}

/// What to fetch of an encrypted file depends on its size.
#[tokio::test]
async fn a_range_needs_the_size_first() {
    for bucket in BUCKETS {
        let (key, content) = (key(bucket), content(SIZE));
        let server = Server::with_file(stored(&key, &content).await).await;
        let file = server.storage.read(&key, 150_000..150_010).await.unwrap();
        let body: Vec<Bytes> = file.body.try_collect().await.unwrap();
        assert_eq!(body.concat(), content[150_000..150_010]);

        let requests = server.requests();
        assert_eq!(requests[0], "HEAD");
        let pinned =
            |request: &String| request.starts_with("GET bytes=") && request.ends_with("\"1\"");
        assert!(requests[1..].iter().all(pinned), "{requests:?}");
    }
}

async fn read_range(server: &Server, key: &ObjectKey, end: u64) -> (Vec<u8>, FileVersion) {
    let file = server.storage.read(key, ..end).await.unwrap();
    let body: Vec<Bytes> = file.body.try_collect().await.unwrap();
    (body.concat(), file.file)
}

/// The answer tells the size and the version.
#[tokio::test]
async fn the_start_of_a_file_takes_one_request() {
    for bucket in BUCKETS {
        for size in [1, 100, 65_535, 65_536, 65_537, SIZE] {
            let (key, content) = (key(bucket), content(size));
            let server = Server::with_file(stored(&key, &content).await).await;
            for end in [1, 10, 65_536, 65_537, SIZE + 1, usize::MAX] {
                let expected = &content[..end.min(size)];
                let (body, _) = read_range(&server, &key, end as u64).await;
                assert!(body == expected, "{bucket}, {end} of {size} bytes");
                let requests = std::mem::take(&mut server.state.lock().unwrap().requests);
                assert_eq!(requests.len(), 1, "{bucket}, {end} of {size}: {requests:?}");
                assert!(requests[0].starts_with("GET"), "{requests:?}");
            }
        }

        // S3 refuses every range of an empty file.
        let key = key(bucket);
        let server = Server::with_file(stored(&key, b"").await).await;
        let empty = server.storage.read(&key, ..10).await;
        assert!(matches!(empty, Err(Error::RangeNotSatisfiable { size: 0 })));

        let server = Server::start(State::default()).await;
        let missing = server.storage.read(&key, ..10).await;
        assert!(matches!(missing, Err(Error::NotFound)));
        assert_eq!(server.requests().len(), 1);
    }
}

#[tokio::test]
async fn a_broken_start_is_continued() {
    for bucket in BUCKETS {
        for (size, end) in [(SIZE, 100_000), (50_000, 65_536)] {
            let (key, content) = (key(bucket), content(size));
            let server = Server::with_file(stored(&key, &content).await).await;
            server.state.lock().unwrap().faults = [Fault::Cut(20_000)].into();
            let (body, _) = read_range(&server, &key, end as u64).await;
            assert!(body == content[..end.min(size)], "{bucket}");
            let requests = server.requests();
            assert_eq!(requests.len(), 2, "{requests:?}");
            assert!(requests[1].starts_with("GET bytes=20000-"), "{requests:?}");
            assert!(requests[1].ends_with("\"1\""), "{requests:?}");
        }
    }
}

#[tokio::test]
async fn another_part_takes_one_request() {
    for bucket in BUCKETS {
        let (key, old, new) = (key(bucket), content(SIZE), vec![7; SIZE]);
        let server = Server::with_file(stored(&key, &old).await).await;
        let (_, file) = read_range(&server, &key, 65_536).await;
        for range in [0..10, 100..150_000, 150_000..150_010, 199_999..SIZE] {
            let stored = range.start as u64..range.end as u64;
            let part = server
                .storage
                .read_part(&file, stored.clone())
                .await
                .unwrap();
            assert_eq!((part.size, part.range), (SIZE as u64, stored));
            let body: Vec<Bytes> = part.body.try_collect().await.unwrap();
            assert!(body.concat() == old[range]);
        }
        let requests = server.requests();
        assert_eq!(requests.len(), 5, "{requests:?}");
        let pinned =
            |request: &String| request.starts_with("GET bytes=") && request.ends_with("\"1\"");
        assert!(requests[1..].iter().all(pinned), "{requests:?}");

        let beyond = server.storage.read_part(&file, SIZE as u64..).await;
        assert!(matches!(beyond, Err(Error::RangeNotSatisfiable { .. })));

        server.state.lock().unwrap().file = Some((stored(&key, &new).await, 2));
        let replaced = server.storage.read_part(&file, 0..10).await;
        assert!(matches!(replaced, Err(Error::Replaced)), "{replaced:?}");
        server.state.lock().unwrap().file = None;
        let missing = server.storage.read_part(&file, 0..10).await;
        assert!(matches!(missing, Err(Error::NotFound)));
    }
}

#[tokio::test]
async fn a_broken_connection_is_continued() {
    for bucket in BUCKETS {
        for cut in [0, 10, 100_000] {
            let (key, content) = (key(bucket), content(SIZE));
            let stored = stored(&key, &content).await;
            let last = stored.len() - 1;
            let server = Server::with_file(stored).await;
            server.state.lock().unwrap().faults = [Fault::Cut(cut)].into();

            assert!(read(&server, &key).await.unwrap() == content);
            // The rest, and only of the same version.
            let rest = format!("GET bytes={cut}-{last} \"1\"");
            assert_eq!(server.requests(), ["GET", &rest], "{bucket}");
        }
    }
}

/// The two halves would not belong together.
#[tokio::test]
async fn a_file_replaced_in_the_meantime_is_not_continued() {
    for bucket in BUCKETS {
        let (key, old, new) = (key(bucket), content(SIZE), vec![7; SIZE]);
        let replaced = async |cut| {
            Server::start(State {
                file: Some((stored(&key, &old).await, 1)),
                next: Some((stored(&key, &new).await, 2)),
                faults: [Fault::Cut(cut)].into(),
                ..State::default()
            })
            .await
        };

        // Nothing was returned yet, so it starts over.
        let server = replaced(10).await;
        assert!(read(&server, &key).await.unwrap() == new);

        // The caller already has the first part.
        let server = replaced(100_000).await;
        let result = read(&server, &key).await;
        assert!(matches!(result, Err(Error::Backend(_))), "{bucket}");
        assert_eq!(server.requests().len(), 2);
    }
}

#[tokio::test]
async fn a_failed_request_is_repeated() {
    for bucket in BUCKETS {
        let (key, content) = (key(bucket), content(SIZE));
        let server = Server::with_file(stored(&key, &content).await).await;
        let fail = |status, times| {
            let faults = (0..times).map(|_| Fault::Status(status)).collect();
            server.state.lock().unwrap().faults = faults;
        };

        fail("503 Service Unavailable", 1);
        assert!(read(&server, &key).await.unwrap() == content);
        let requests = server.requests();
        assert_eq!(requests[..2], ["GET", "HEAD"]);
        assert!(requests[2].ends_with("\"1\""), "{requests:?}");

        // Another attempt would not help.
        fail("403 Forbidden", 2);
        let refused = server.storage.read(&key, ..).await;
        assert!(matches!(refused, Err(Error::Backend(_))));
        assert_eq!(server.requests()[3..], ["GET", "HEAD"]);
    }
}
