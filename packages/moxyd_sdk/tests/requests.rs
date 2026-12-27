//! Requests to something that is not moxyd, for what moxyd does only seldom.
//! The tests of `moxyd_cli` use the real one.

mod support;

use std::{
    convert::Infallible,
    error::Error as _,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};

use bytes::Bytes;
use futures_util::{StreamExt, stream};
use moxyd_sdk::{Area, Error, MediaType, Moxyd, Uuid};
use support::moxyd;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    time::{sleep, timeout},
};

const ID: &str = "01a2a995-da60-7000-8000-000000000001";
const STORED: &str = r#"{"id":"01a2a995-da60-7000-8000-000000000001","content_type":"text/plain","size":4,"orig":"x"}"#;

/// What the server does with one connection.
#[derive(Clone)]
enum Action {
    /// Reads the whole request and sends this.
    Answer(String),
    /// Reads the whole request and closes the connection.
    Close,
    /// Reads only the headers and sends this.
    Refuse(String),
    /// Reads only the headers, and never answers.
    Hang,
}

struct Server {
    address: String,
    moxyd: Moxyd,
    /// Every request as it was received.
    requests: Arc<Mutex<Vec<Vec<u8>>>>,
}

fn answer(status: &str, body: &str) -> Action {
    Action::Answer(response(status, body))
}

fn response(status: &str, body: &str) -> String {
    let size = body.len();
    format!("HTTP/1.1 {status}\r\nContent-Length: {size}\r\nConnection: close\r\n\r\n{body}")
}

/// One action for every connection, the last one again and again.
async fn serve(actions: Vec<Action>) -> Server {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let requests = Arc::new(Mutex::new(Vec::new()));
    let received = requests.clone();
    tokio::spawn(async move {
        let mut count = 0;
        loop {
            let (stream, _) = listener.accept().await.unwrap();
            let action = actions[count.min(actions.len() - 1)].clone();
            count += 1;
            tokio::spawn(handle(stream, action, received.clone()));
        }
    });
    let address = format!("http://{address}/");
    let moxyd = moxyd(|settings| settings.endpoint = Some(address.clone()));
    Server {
        address,
        moxyd,
        requests,
    }
}

async fn handle(mut stream: TcpStream, action: Action, requests: Arc<Mutex<Vec<Vec<u8>>>>) {
    let mut data = Vec::new();
    let is_whole = |data: &[u8]| {
        let text = String::from_utf8_lossy(data);
        let Some((head, body)) = text.split_once("\r\n\r\n") else {
            return false;
        };
        let head = head.to_ascii_lowercase();
        match head.split_once("content-length: ") {
            _ if matches!(action, Action::Refuse(_) | Action::Hang) => true,
            Some((_, size)) => {
                body.len() >= size.split("\r\n").next().unwrap().parse::<usize>().unwrap()
            }
            None if head.contains("transfer-encoding") => body.ends_with("0\r\n\r\n"),
            None => true,
        }
    };
    let mut complete = true;
    while !is_whole(&data) {
        if !matches!(stream.read_buf(&mut data).await, Ok(1..)) {
            complete = false;
            break;
        }
    }
    // A request that was aborted is marked.
    if !complete {
        data = b"aborted".into();
    }
    requests.lock().unwrap().push(data);
    match &action {
        Action::Answer(text) | Action::Refuse(text) if complete => {
            stream.write_all(text.as_bytes()).await.unwrap();
            // Until the client has read it.
            sleep(Duration::from_millis(500)).await;
        }
        Action::Hang => sleep(Duration::from_secs(60)).await,
        _ => {}
    }
}

impl Server {
    fn area(&self) -> Area {
        let bucket = self.moxyd.bucket("my-bucket").unwrap();
        bucket.tenant_value("users", "1").unwrap()
    }

    async fn exists(&self) -> Result<bool, Error> {
        let id: Uuid = ID.parse().unwrap();
        let object = self.area().object(MediaType::Files, id).unwrap();
        object.exists().await
    }

    fn requests(&self) -> Vec<String> {
        let requests = self.requests.lock().unwrap();
        let text = |data: &Vec<u8>| String::from_utf8_lossy(data).into_owned();
        requests.iter().map(text).collect()
    }

    async fn wait_for_request(&self) -> String {
        for _ in 0..200 {
            if let Some(request) = self.requests().pop() {
                return request;
            }
            sleep(Duration::from_millis(10)).await;
        }
        panic!("no request");
    }
}

/// With all sources. No tokens, signatures or URLs.
fn check_text(err: &Error) -> String {
    let mut text = format!("{err:?} {err}");
    let mut source = err.source();
    while let Some(err) = source {
        text += &format!(" {err:?} {err}");
        source = err.source();
    }
    for secret in ["sig=", "token=", "v1.backend-1", "/moxyd/my-bucket"] {
        assert!(!text.contains(secret), "{text}");
    }
    text
}

#[tokio::test]
async fn exists() {
    for (status, expected) in [("200 OK", true), ("404 Not Found", false)] {
        let server = serve(vec![answer(status, "")]).await;
        assert_eq!(server.exists().await.unwrap(), expected);
        let request = server.requests().remove(0);
        let start = format!("HEAD /moxyd/my-bucket/users/1/files/{ID}?for=exists&key=backend-1&");
        assert!(request.starts_with(&start), "{request}");
    }
    for (status, text) in [
        ("401 Unauthorized", "wrong secret for key `backend-1`"),
        ("403 Forbidden", "does not allow"),
        ("500 Internal Server Error", "500"),
        ("503 Service Unavailable", "busy"),
        // Never followed.
        ("302 Found\r\nLocation: /ping", "302"),
    ] {
        let server = serve(vec![answer(status, "")]).await;
        let err = server.exists().await.unwrap_err();
        assert!(check_text(&err).contains(text), "{err}");
        assert_eq!(server.requests().len(), 1);
    }
}

#[tokio::test]
async fn without_an_answer() {
    let server = serve(vec![Action::Close]).await;
    let err = server.exists().await.unwrap_err();
    assert!(matches!(err, Error::Request(_)));
    check_text(&err);

    // Nobody is there.
    let port = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = port.local_addr().unwrap();
    drop(port);
    let moxyd = moxyd(|settings| settings.endpoint = Some(format!("http://{address}")));
    let err = moxyd.check_connection().await.unwrap_err();
    assert!(matches!(err, Error::Request(_)));
    check_text(&err);

    let server = serve(vec![Action::Hang]).await;
    let begin = Instant::now();
    let err = server.exists().await.unwrap_err();
    assert!(matches!(err, Error::Request(_)));
    check_text(&err);
    assert!((4..8).contains(&begin.elapsed().as_secs()));

    let moxyd = support::moxyd(|_| {});
    let err = moxyd.check_connection().await.unwrap_err();
    assert!(err.to_string().contains("`endpoint`"), "{err}");
}

#[tokio::test]
async fn check_connection() {
    let server = serve(vec![answer("404 Not Found", "")]).await;
    server.moxyd.check_connection().await.unwrap();
    assert!(server.requests()[0].starts_with("HEAD /moxyd/my-bucket/files/"));

    // A value that fits the pattern.
    let find = |pattern: Option<&str>, public| {
        let pattern = pattern.map(str::to_owned);
        move |settings: &mut moxyd_sdk::Settings| {
            let bucket = settings.config.buckets.get_mut("my-bucket").unwrap();
            bucket.no_tenant = None;
            let users = bucket.tenants.get_mut("users").unwrap();
            users.place.public = public;
            if let Some(pattern) = pattern {
                users.parameter.as_mut().unwrap().pattern = pattern;
            }
        }
    };
    for (pattern, public, start) in [
        (None, false, "HEAD /moxyd/my-bucket/users/1/files/"),
        (
            Some("[0-9a-f]{8}(-[0-9a-f]{4}){3}-[0-9a-f]{12}"),
            false,
            "HEAD /moxyd/my-bucket/users/00000000-0000-",
        ),
        (
            Some("[a-z]{5}"),
            false,
            "HEAD /moxyd/my-bucket/users/aaaaa/",
        ),
        // Only whether somebody answers.
        (Some("user-[0-9]+"), false, "GET /ping "),
        (None, true, "GET /ping "),
    ] {
        let server = serve(vec![answer("200 OK", "")]).await;
        let moxyd = moxyd(|settings| {
            find(pattern, public)(settings);
            settings.endpoint = Some(server.address.clone());
        });
        moxyd.check_connection().await.unwrap();
        let request = server.requests().remove(0);
        assert!(request.starts_with(start), "{request}");
    }
}

#[tokio::test]
async fn uploads() {
    let server = serve(vec![answer("201 Created", STORED)]).await;
    // Not `'static`, like a field of a form.
    let text = String::from("text");
    let parts = || {
        let parts = ["", &text[..1], "", &text[1..]];
        stream::iter(parts.map(|part| Ok::<_, Infallible>(Bytes::copy_from_slice(part.as_bytes()))))
    };
    let upload = server.area().upload(MediaType::Files);
    let uploaded = upload.clone().send(parts()).await.unwrap();
    assert_eq!(uploaded.object.id().to_string(), ID);
    assert_eq!((uploaded.size, &*uploaded.content_type), (4, "text/plain"));
    assert_eq!(uploaded.image, None);
    upload.clone().size(4).send(parts()).await.unwrap();
    upload
        .clone()
        .send_bytes(text.clone().into())
        .await
        .unwrap();
    upload.clone().send_bytes(Bytes::new()).await.unwrap();

    let requests = server.requests();
    for request in &requests {
        let start = "POST /moxyd/my-bucket/users/1/files?token=v1.backend-1.";
        assert!(request.starts_with(start), "{request}");
        assert!(!request.to_ascii_lowercase().contains("content-type"));
    }
    assert!(requests[0].contains("transfer-encoding: chunked"));
    for request in &requests[1..3] {
        assert!(request.contains("content-length: 4\r\n"), "{request}");
        assert!(request.ends_with("\r\n\r\ntext"), "{request}");
    }

    // Everything but an answer of moxyd.
    for body in ["", "{}", "<html>", &STORED.replace("01a2", "zzzz")] {
        let server = serve(vec![answer("201 Created", body)]).await;
        let upload = server.area().upload(MediaType::Files);
        let err = upload.send(parts()).await.unwrap_err();
        assert!(matches!(err, Error::Request(_)), "{body} {err}");
    }
}

/// Nothing may look like a whole file.
#[tokio::test]
async fn aborted_uploads() {
    let part = || Ok(Bytes::from_static(b"part"));
    let fail = || Err("no virus please");
    for (parts, size) in [
        (vec![fail()], None),
        (vec![part(), fail()], None),
        // Everything was there before the error.
        (vec![part(), fail()], Some(4)),
        (vec![part(), part(), fail()], Some(8)),
        (vec![fail()], Some(0)),
    ] {
        let server = serve(vec![answer("201 Created", STORED)]).await;
        let mut upload = server.area().upload(MediaType::Files);
        if let Some(size) = size {
            upload = upload.size(size);
        }
        // Slow enough for the first parts to arrive.
        let body = stream::iter(parts).then(async |part| {
            sleep(Duration::from_millis(100)).await;
            part
        });
        let err = upload.send(body).await.unwrap_err();
        assert!(matches!(&err, Error::Body(source) if source.to_string() == "no virus please"));
        assert_eq!(server.wait_for_request().await, "aborted");
    }

    for size in [3, 5] {
        let server = serve(vec![answer("201 Created", STORED)]).await;
        let upload = server.area().upload(MediaType::Files).size(size);
        let body = stream::iter([Ok::<_, Infallible>(Bytes::from_static(b"part"))]);
        let err = upload.send(body).await.unwrap_err();
        assert!(matches!(err, Error::InvalidArgument(_)), "{err}");
    }

    // The client of the backend has gone, so the whole future is dropped.
    let server = serve(vec![answer("201 Created", STORED)]).await;
    let upload = server.area().upload(MediaType::Files);
    let body = stream::iter([part(), part(), part()]).chain(stream::pending());
    let result = timeout(Duration::from_millis(300), upload.send(body)).await;
    assert!(result.is_err());
    assert_eq!(server.wait_for_request().await, "aborted");
}

#[tokio::test]
async fn refusals() {
    let json = r#"{"error":"stable","message":"for people"}"#;
    for (status, body, error) in [
        ("408 Request Timeout", json, "stable"),
        ("413 Payload Too Large", json, "stable"),
        ("415 Unsupported Media Type", json, "stable"),
        ("422 Unprocessable Entity", json, "stable"),
        // From a reverse proxy.
        ("413 Payload Too Large", "<html>", "too_large"),
    ] {
        let refusal = Action::Refuse(response(status, body));
        let server = serve(vec![refusal]).await;
        let upload = server.area().upload(MediaType::Files);
        // Never ends, so nobody waits for the end.
        let body = stream::iter([Ok::<_, Infallible>(Bytes::from_static(b"part"))]);
        let result = upload.send(body.chain(stream::pending()));
        let err = timeout(Duration::from_secs(5), result).await.unwrap();
        let err = err.unwrap_err();
        assert!(err.is_bad_input());
        let Error::Refused(refusal) = &err else {
            panic!("{err}");
        };
        assert_eq!(refusal.status.to_string(), status[..3]);
        assert_eq!(refusal.error, error);
        check_text(&err);
    }
}

#[tokio::test]
async fn repeated_after_a_broken_connection() {
    // Still busy with the first attempt.
    let busy = answer("503 Service Unavailable", "");
    let server = serve(vec![Action::Close, busy.clone(), answer("200 OK", STORED)]).await;
    let upload = server.area().upload(MediaType::Files);
    let uploaded = upload.clone().send_bytes("text".into()).await.unwrap();
    assert_eq!(uploaded.object.id().to_string(), ID);
    let requests = server.requests();
    assert_eq!(requests.len(), 3);
    // With the same token, otherwise it would be stored twice.
    let target = |request: &str| request.split(' ').nth(1).unwrap().to_owned();
    assert_eq!(target(&requests[0]), target(&requests[1]));
    assert_eq!(target(&requests[0]), target(&requests[2]));

    // Only once.
    let server = serve(vec![Action::Close]).await;
    let upload = server.area().upload(MediaType::Files);
    let err = upload.clone().send_bytes("text".into()).await.unwrap_err();
    assert!(matches!(err, Error::Request(_)));
    check_text(&err);
    assert_eq!(server.requests().len(), 2);

    // A stream is gone.
    let body = stream::iter([Ok::<_, Infallible>(Bytes::from_static(b"text"))]);
    upload.send(body).await.unwrap_err();
    assert_eq!(server.requests().len(), 3);

    let server = serve(vec![busy]).await;
    let upload = server.area().upload(MediaType::Files);
    let err = upload.send_bytes("text".into()).await.unwrap_err();
    assert!(matches!(err, Error::Busy));
    assert_eq!(server.requests().len(), 1);
}

/// The memory does not depend on the size of the file.
#[tokio::test]
async fn a_slow_moxyd_slows_down_the_stream() {
    const PART: usize = 1 << 20;
    let server = serve(vec![Action::Hang]).await;
    let taken = AtomicUsize::new(0);
    let part = Bytes::from(vec![0; PART]);
    let body = stream::repeat_with(|| {
        taken.fetch_add(1, Ordering::Relaxed);
        Ok::<_, Infallible>(part.clone())
    });
    let upload = server.area().upload(MediaType::Files);
    let result = timeout(Duration::from_secs(1), upload.send(body)).await;
    assert!(result.is_err());
    // Mostly the buffers of the system.
    let taken = taken.load(Ordering::Relaxed);
    assert!((1..20).contains(&taken), "{taken} MiB");
}
