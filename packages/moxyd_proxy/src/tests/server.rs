//! With real sockets: timeouts, slow clients and the shutdown.

use std::{
    net::SocketAddr,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering::Relaxed},
    },
    time::Instant,
};

use axum::{Router, routing::get};
use bytes::Bytes;
use futures::stream;
use moxyd_core::internals::Op;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    sync::oneshot,
    task::JoinHandle,
    time::{sleep, timeout},
};

use super::*;

struct Running {
    address: SocketAddr,
    stop: Option<oneshot::Sender<()>>,
    server: JoinHandle<Result<()>>,
}

async fn start(env: &Env, router: Router) -> Running {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let (stop, stopped) = oneshot::channel();
    let server = env.proxy.clone().serve(router, listener, async {
        let _ = stopped.await;
    });
    Running {
        address,
        stop: Some(stop),
        server: tokio::spawn(server),
    }
}

impl Running {
    async fn connect(&self) -> TcpStream {
        TcpStream::connect(self.address).await.unwrap()
    }

    /// Sends this and reads until the server closes the connection.
    async fn send(&self, text: &str) -> String {
        let mut client = self.connect().await;
        client.write_all(text.as_bytes()).await.unwrap();
        read_all(&mut client).await
    }

    fn stop(&mut self) {
        self.stop.take().unwrap().send(()).unwrap();
    }
}

async fn read_all(client: &mut TcpStream) -> String {
    let mut data = vec![];
    // A reset is an end too.
    let _ = timeout(ms(20_000), client.read_to_end(&mut data))
        .await
        .expect("the connection stays open");
    String::from_utf8_lossy(&data).into()
}

/// Reads until this text.
async fn read_until(client: &mut TcpStream, end: &str) -> String {
    let mut data = vec![];
    while !data.ends_with(end.as_bytes()) {
        let byte = timeout(ms(20_000), client.read_u8()).await.unwrap();
        data.push(byte.unwrap());
    }
    String::from_utf8(data).unwrap()
}

fn get_request(path: &str, headers: &str) -> String {
    format!("GET {path} HTTP/1.1\r\nHost: a\r\nConnection: close\r\n{headers}\r\n")
}

fn post_head(path: &str, size: usize) -> String {
    format!("POST /moxyd{path} HTTP/1.1\r\nHost: a\r\nContent-Length: {size}\r\n\r\n")
}

#[tokio::test]
async fn responses_on_the_wire() {
    let env = Env::new();
    let server = start(&env, env.proxy.router()).await;
    let path = env.stored(SAFE, PUBLIC, "files", b"some text").await;
    let path = format!("/moxyd{path}/_orig");

    let full = server.send(&get_request(&path, "")).await;
    assert!(full.starts_with("HTTP/1.1 200 OK\r\n"), "{full}");
    assert!(full.contains("content-length: 9\r\n"), "{full}");
    assert!(full.ends_with("\r\n\r\nsome text"), "{full}");

    let etag = full.lines().find_map(|line| line.strip_prefix("etag: "));
    let condition = format!("If-None-Match: {}\r\n", etag.unwrap());
    let head = get_request(&path, "").replacen("GET", "HEAD", 1);
    let options = get_request(&path, "").replacen("GET", "OPTIONS", 1);
    for (request, status, length) in [
        (get_request(&path, &condition), "304", None),
        (head, "200", Some("content-length: 9")),
        (options, "204", None),
    ] {
        let answer = server.send(&request).await;
        assert!(
            answer.starts_with(&format!("HTTP/1.1 {status}")),
            "{answer}"
        );
        // Nothing after the headers.
        assert!(answer.ends_with("\r\n\r\n"), "{answer}");
        assert_eq!(answer.matches("\r\n\r\n").count(), 1, "{answer}");
        assert!(!answer.contains("transfer-encoding"), "{answer}");
        let found = answer
            .lines()
            .find(|line| line.starts_with("content-length"));
        assert_eq!(found, length, "{answer}");
    }
}

/// The client sees that `Content-Length` was not reached.
#[tokio::test]
async fn damaged_file_closes_the_connection() {
    let env = Env::new();
    let server = start(&env, env.proxy.router()).await;
    let path = env.stored(SAFE, PUBLIC, "files", &numbers(200_000)).await;

    // Damage the end of the only large file.
    let mut dirs = vec![env._dir.path().to_owned()];
    while let Some(dir) = dirs.pop() {
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                dirs.push(path);
            } else if path.ends_with("_orig") {
                let mut data = std::fs::read(&path).unwrap();
                *data.last_mut().unwrap() ^= 1;
                std::fs::write(&path, data).unwrap();
            }
        }
    }

    let request = get_request(&format!("/moxyd{path}/_orig"), "");
    let answer = server.send(&request).await;
    // Even the headers can be missing, if they were not sent yet.
    assert!(answer.len() < 200_000, "{}", answer.len());
}

/// The client sends everything before it looks at the answer, like a browser.
#[tokio::test]
async fn refused_upload_gets_its_status() {
    let env = Env::new();
    let server = start(&env, env.proxy.router()).await;
    let part = vec![0; 64 * 1024];
    // More than the buffers of the system hold.
    let parts = 400;

    for (path, status) in [
        ("/safe/files".into(), "401"),
        (env.upload_path(SAFE, "", "files"), "413"),
        ("/safe/what".into(), "404"),
    ] {
        let mut client = server.connect().await;
        let head = post_head(&path, parts * part.len());
        client.write_all(head.as_bytes()).await.unwrap();
        for _ in 0..parts {
            client.write_all(&part).await.unwrap();
        }
        let answer = read_until(&mut client, "\r\n\r\n").await;
        assert!(
            answer.starts_with(&format!("HTTP/1.1 {status}")),
            "{answer}"
        );
    }

    // One that never ends does not have to.
    let mut client = server.connect().await;
    let head = post_head("/safe/files", 1000);
    client.write_all(head.as_bytes()).await.unwrap();
    let begin = Instant::now();
    let answer = read_until(&mut client, "\r\n\r\n").await;
    assert!(answer.starts_with("HTTP/1.1 401"), "{answer}");
    assert!(begin.elapsed() < ms(1000));
    // Nobody waits for the rest forever.
    read_all(&mut client).await;
    assert!((ms(1500)..ms(5000)).contains(&begin.elapsed()));
}

/// Like above, but the answer is the one of the first upload.
#[tokio::test]
async fn repeated_upload_gets_its_answer() {
    let env = Env::new();
    let server = start(&env, env.proxy.router()).await;
    let path = env.upload_path(SAFE, "", "files");
    let mut answers = Vec::new();
    for (status, parts) in [("201", 1), ("200", 400)] {
        let part = vec![0; 4];
        let part = match parts {
            1 => part,
            // As much as the limit allows.
            _ => vec![0; 700],
        };
        let mut client = server.connect().await;
        let head = post_head(&path, parts * part.len());
        client.write_all(head.as_bytes()).await.unwrap();
        for _ in 0..parts {
            client.write_all(&part).await.unwrap();
        }
        let answer = read_until(&mut client, "}").await;
        let start = format!("HTTP/1.1 {status}");
        assert!(answer.starts_with(&start), "{answer}");
        answers.push(answer.split_once("\r\n\r\n").unwrap().1.to_owned());
    }
    assert_eq!(answers[0], answers[1]);
}

/// Longer than what is read of a refused one.
#[tokio::test]
async fn slow_repeated_upload_gets_its_answer() {
    let env = Env::new();
    let server = start(&env, env.proxy.router()).await;
    let path = env.upload_path(SAFE, "", "files");
    let part = vec![0; 10_000];
    let send = async |client: &mut TcpStream, parts: usize, pause| {
        let head = post_head(&path, parts * part.len());
        client.write_all(head.as_bytes()).await.unwrap();
        for _ in 0..parts {
            sleep(pause).await;
            client.write_all(&part).await.unwrap();
        }
        read_until(client, "}").await
    };
    let mut client = server.connect().await;
    let first = send(&mut client, 1, ms(0)).await;
    assert!(first.starts_with("HTTP/1.1 201"), "{first}");
    // Twice, because the connection can still be used.
    for _ in 0..2 {
        let again = send(&mut client, 30, ms(100)).await;
        assert!(again.starts_with("HTTP/1.1 200"), "{again}");
        let json = |answer: &str| answer.split_once("\r\n\r\n").unwrap().1.to_owned();
        assert_eq!(json(&again), json(&first));
    }
}

/// The rest of a repeated upload has the limits of every upload.
#[tokio::test]
async fn repeated_upload_that_never_ends() {
    let env = Env::with(|core, _| core.limits.upload_idle_timeout = ms(500));
    let server = start(&env, env.proxy.router()).await;
    let path = env.upload_path(SAFE, "", "files");
    let mut client = server.connect().await;
    let head = post_head(&path, 4) + "text";
    client.write_all(head.as_bytes()).await.unwrap();
    read_until(&mut client, "}").await;

    // Stops in the middle.
    let mut client = server.connect().await;
    let head = post_head(&path, 1000) + "text";
    client.write_all(head.as_bytes()).await.unwrap();
    let begin = Instant::now();
    let answer = read_all(&mut client).await;
    assert!(answer.starts_with("HTTP/1.1 200"), "{answer}");
    assert!((ms(400)..ms(3000)).contains(&begin.elapsed()));

    // Has no size, and is larger than allowed.
    let mut client = server.connect().await;
    let head =
        format!("POST /moxyd{path} HTTP/1.1\r\nHost: a\r\nTransfer-Encoding: chunked\r\n\r\n");
    client.write_all(head.as_bytes()).await.unwrap();
    let chunk = [b"10000\r\n".as_slice(), &[0; 0x10000], b"\r\n"].concat();
    let endless = async { while client.write_all(&chunk).await.is_ok() {} };
    timeout(ms(10_000), endless)
        .await
        .expect("it is read forever");
}

/// A client that waits for a permission to send does not get it for nothing.
#[tokio::test]
async fn refused_before_100_continue() {
    let env = Env::new();
    let server = start(&env, env.proxy.router()).await;
    let ask = async |path: &str| {
        let mut client = server.connect().await;
        let head = post_head(path, 4).replace("\r\n\r\n", "\r\nExpect: 100-continue\r\n\r\n");
        client.write_all(head.as_bytes()).await.unwrap();
        let answer = read_until(&mut client, "\r\n\r\n").await;
        (client, answer)
    };

    let begin = Instant::now();
    let (_, answer) = ask("/safe/files").await;
    assert!(answer.starts_with("HTTP/1.1 401"), "{answer}");
    assert!(begin.elapsed() < ms(1000));

    let path = env.upload_path(SAFE, "", "files");
    let (mut client, answer) = ask(&path).await;
    assert!(answer.starts_with("HTTP/1.1 100"), "{answer}");
    client.write_all(b"text").await.unwrap();
    let answer = read_until(&mut client, "\r\n\r\n").await;
    assert!(answer.starts_with("HTTP/1.1 201"), "{answer}");

    let begin = Instant::now();
    let (_, answer) = ask(&path).await;
    assert!(answer.starts_with("HTTP/1.1 200"), "{answer}");
    assert!(begin.elapsed() < ms(1000));
}

/// Also without a size: an upload that was cut off must not look complete.
#[tokio::test]
async fn interrupted_uploads_are_not_stored() {
    let env = Env::new();
    let server = start(&env, env.proxy.router()).await;
    let path = env.upload_path(SAFE, "", "files");
    let sized = post_head(&path, 100) + "some text";
    let chunked = format!(
        "POST /moxyd{path} HTTP/1.1\r\nHost: a\r\nTransfer-Encoding: chunked\r\n\r\n4\r\ntext\r\n"
    );
    for text in [sized, chunked] {
        let mut client = server.connect().await;
        client.write_all(text.as_bytes()).await.unwrap();
        sleep(ms(200)).await;
        drop(client);
        sleep(ms(500)).await;
        let calls = faults(&env.core).take_calls();
        let meta = |(op, part): &(Op, Option<moxyd_storage::Part>)| {
            *op == Op::Write && *part == Some(moxyd_storage::Part::Meta)
        };
        assert!(!calls.iter().any(meta), "{calls:?}");
    }
}

/// More than the buffers of any system hold.
const LARGE: usize = 32 << 20;

/// Counts bodies that are not dropped yet. The one of `/flood` is endless, the
/// one of `/large` has a `Content-Length`, like everything that moxyd sends.
fn flood(alive: &Arc<AtomicUsize>) -> Router {
    struct Guard(Arc<AtomicUsize>);
    impl Drop for Guard {
        fn drop(&mut self) {
            self.0.fetch_sub(1, Relaxed);
        }
    }

    let handler = |size: Option<usize>| {
        let alive = alive.clone();
        move || async move {
            alive.fetch_add(1, Relaxed);
            let state = (Guard(alive), size.unwrap_or(usize::MAX));
            let body = Body::from_stream(stream::unfold(state, |(guard, left)| async move {
                let part = Bytes::from_static(&[0; 64 * 1024]);
                let left = left.checked_sub(part.len())?;
                Some((Ok::<_, axum::Error>(part), (guard, left)))
            }));
            let mut response = Response::new(body);
            if let Some(size) = size {
                let headers = response.headers_mut();
                headers.insert("content-length", size.into());
            }
            response
        }
    };
    Router::new()
        .route("/flood", get(handler(None)))
        .route("/large", get(handler(Some(LARGE))))
}

/// On Linux, the system accepts more and more from the server at first. This
/// must not count as progress of the client.
#[tokio::test]
async fn client_that_stops_reading() {
    let env = Env::new();
    let alive = Arc::new(AtomicUsize::new(0));
    let server = start(&env, env.proxy.router().merge(flood(&alive))).await;
    for path in ["/flood", "/large"] {
        let mut client = server.connect().await;
        let request = get_request(path, "");
        client.write_all(request.as_bytes()).await.unwrap();
        read_until(&mut client, "\r\n\r\n").await;
        assert_eq!(alive.load(Relaxed), 1);

        let begin = Instant::now();
        while alive.load(Relaxed) > 0 {
            // Two timeouts of one second, and some time for a slow computer.
            assert!(begin.elapsed() < ms(2800), "{path}: still connected");
            sleep(ms(20)).await;
        }
        assert!(begin.elapsed() > ms(900), "{path}: {:?}", begin.elapsed());
    }
}

/// Reads much less within the timeout than the buffers of the system hold.
#[tokio::test]
async fn client_that_reads_slowly() {
    let env = Env::new();
    let alive = Arc::new(AtomicUsize::new(0));
    let server = start(&env, env.proxy.router().merge(flood(&alive))).await;
    let read = async |path: &str| {
        // With a large buffer, the system itself would send nothing for a while.
        let socket = tokio::net::TcpSocket::new_v4().unwrap();
        socket.set_recv_buffer_size(64 * 1024).unwrap();
        let mut client = socket.connect(server.address).await.unwrap();
        let request = get_request(path, "");
        client.write_all(request.as_bytes()).await.unwrap();

        let mut part = vec![0; 16 * 1024];
        let begin = Instant::now();
        while begin.elapsed() < ms(6000) {
            client.read_exact(&mut part).await.unwrap();
            sleep(ms(50)).await;
        }
        client
    };
    let _clients = tokio::join!(read("/flood"), read("/large"));
    assert_eq!(alive.load(Relaxed), 2);
}

/// The timer runs only while a write waits.
#[tokio::test]
async fn slow_generation_is_not_a_slow_client() {
    let env = Env::with(|_, proxy| proxy.response_idle_timeout = ms(200));
    let path = env.stored(SAFE, PUBLIC, "images", png()).await;
    faults(&env.core).set(|op, _| match op {
        Op::Read => Action::Wait(ms(500)),
        _ => Action::Pass,
    });
    let server = start(&env, env.proxy.router()).await;
    let request = get_request(&format!("/moxyd{path}/small.webp"), "");
    let answer = server.send(&request).await;
    assert!(answer.starts_with("HTTP/1.1 200"), "{answer}");
}

/// Also for the second request on a connection. An idle connection stays open
/// longer, see `HeadTimer`.
#[tokio::test]
async fn headers_that_never_end() {
    let env = Env::new();
    let server = start(&env, env.proxy.router()).await;
    let ping = b"GET /ping HTTP/1.1\r\nHost: a\r\n\r\n";
    let part = b"GET /ping HTTP/1.1\r\nHost: a\r\n";

    let never_ends = async |after_another: bool| {
        let mut client = server.connect().await;
        if after_another {
            client.write_all(ping).await.unwrap();
            read_until(&mut client, "pong").await;
            sleep(ms(500)).await;
        }
        client.write_all(part).await.unwrap();
        let begin = Instant::now();
        assert_eq!(read_all(&mut client).await, "");
        let elapsed = begin.elapsed();
        assert!((ms(9000)..ms(13_000)).contains(&elapsed), "{elapsed:?}");
    };
    let idle = async {
        let mut client = server.connect().await;
        client.write_all(ping).await.unwrap();
        read_until(&mut client, "pong").await;
        sleep(ms(12_000)).await;
        client.write_all(ping).await.unwrap();
        read_until(&mut client, "pong").await;
    };
    tokio::join!(never_ends(false), never_ends(true), idle);
}

#[tokio::test]
async fn shutdown_finishes_what_is_running() {
    let env = Env::new();
    let mut server = start(&env, env.proxy.router()).await;
    let mut idle = server.connect().await;
    let mut used = server.connect().await;
    used.write_all(b"GET /ping HTTP/1.1\r\nHost: a\r\n\r\n")
        .await
        .unwrap();
    read_until(&mut used, "pong").await;
    let mut upload = server.connect().await;
    let head = post_head(&env.upload_path(SAFE, "", "files"), 8);
    upload.write_all(head.as_bytes()).await.unwrap();
    upload.write_all(b"some").await.unwrap();
    sleep(ms(200)).await;

    let begin = Instant::now();
    server.stop();
    assert_eq!(read_all(&mut idle).await, "");
    assert_eq!(read_all(&mut used).await, "");
    assert!(begin.elapsed() < ms(500));
    assert!(TcpStream::connect(server.address).await.is_err());

    upload.write_all(b"text").await.unwrap();
    let answer = read_all(&mut upload).await;
    assert!(answer.starts_with("HTTP/1.1 201"), "{answer}");
    timeout(ms(1000), server.server)
        .await
        .expect("nothing is left to wait for")
        .unwrap()
        .unwrap();
    // `Core` is shut down too.
    let answer = env.upload(SAFE, "", "files", b"text").await;
    answer.assert_error(503, "busy");
}

#[tokio::test]
async fn shutdown_keeps_the_timeout() {
    let env = Env::with(|_, proxy| {
        proxy.shutdown_timeout = ms(500);
        proxy.response_idle_timeout = HOUR;
    });
    faults(&env.core).set(|op, _| match op {
        Op::Write => Action::Wait(HOUR),
        _ => Action::Pass,
    });
    let alive = Arc::new(AtomicUsize::new(0));
    let mut server = start(&env, env.proxy.router().merge(flood(&alive))).await;
    let mut reader = server.connect().await;
    let request = get_request("/flood", "");
    reader.write_all(request.as_bytes()).await.unwrap();
    let mut upload = server.connect().await;
    let head = post_head(&env.upload_path(SAFE, "", "files"), 4);
    upload.write_all(head.as_bytes()).await.unwrap();
    upload.write_all(b"text").await.unwrap();
    sleep(ms(200)).await;
    assert_eq!(alive.load(Relaxed), 1);

    let begin = Instant::now();
    server.stop();
    timeout(ms(3000), server.server)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert!(begin.elapsed() >= ms(500));
    assert_eq!(alive.load(Relaxed), 0);
}
