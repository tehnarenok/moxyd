use std::{
    io::Write,
    net::{TcpListener, TcpStream},
    thread::sleep,
    time::{Duration, Instant},
};

use crate::support::*;

const SECOND: Duration = Duration::from_secs(1);

#[test]
fn upload_read_and_stop() {
    let env = Env::new();
    let server = env.serve();
    let url = env.token(&["write", "family", "files", "--url"]);
    let uploaded = server.upload(&url, PDF);

    let cookie = env.token(&["read", "family"]);
    let cookie = format!("Cookie: moxyd_token={cookie}\r\n");
    let orig = uploaded["orig"].as_str().unwrap();
    assert_eq!(server.get(orig, "").status, 401);
    let read = server.get(orig, &cookie);
    assert_eq!((read.status, &*read.body), (200, PDF));
    assert_eq!(server.get("/ping", "").body, b"pong");

    let (code, output) = server.stop();
    assert_eq!(code, 0, "{output}");
    // Everything is JSON, with a line for each request but `/ping`.
    let lines: Vec<serde_json::Value> = output
        .lines()
        .map(|line| serde_json::from_str(line).unwrap_or_else(|_| panic!("{line}")))
        .collect();
    let requests: Vec<_> = lines
        .iter()
        .filter(|line| line["message"] == "request")
        .collect();
    let path = orig.strip_prefix(BASE).unwrap();
    let expected = [
        ("POST", "/moxyd/family/files", 201),
        ("GET", path, 401),
        ("GET", path, 200),
    ];
    assert_eq!(requests.len(), expected.len(), "{output}");
    for (line, (method, path, status)) in requests.iter().zip(expected) {
        assert_eq!(line["level"], "INFO");
        assert_eq!(line["http.request.method"], method);
        assert_eq!(line["url.path"], path);
        assert_eq!(line["http.response.status_code"], status);
        assert!(line["duration_ms"].is_u64(), "{line}");
    }
    // Only at the first start.
    assert_eq!(lines[0]["message"], "a new encryption key for this storage");
    let ready = &lines[1];
    assert_eq!(ready["message"], "moxyd is ready");
    assert_eq!(ready["buckets"], 2);
    assert_eq!(ready["version"], env!("CARGO_PKG_VERSION"));
    assert_eq!(lines.last().unwrap()["message"], "moxyd has stopped");
}

/// The upload has begun, but its last byte is missing.
fn begin_upload(env: &Env, server: &Server) -> TcpStream {
    let url = env.token(&["write", "family", "files", "--url"]);
    let mut stream = server.connect();
    let (start, _) = PDF.split_at(PDF.len() - 1);
    let head = head("POST", &url, "Expect: 100-continue\r\n", PDF.len());
    stream.write_all(head.as_bytes()).unwrap();
    // It asks for the body, so the request is running.
    let mut answer = [0; 25];
    std::io::Read::read_exact(&mut stream, &mut answer).unwrap();
    assert_eq!(&answer, b"HTTP/1.1 100 Continue\r\n\r\n");
    stream.write_all(start).unwrap();
    stream
}

#[test]
fn stop_finishes_an_upload() {
    for signal in ["TERM", "INT"] {
        let env = Env::new();
        let server = env.serve();
        let mut upload = begin_upload(&env, &server);
        server.process.signal(signal);
        server.process.wait_for("stopping");
        sleep(SECOND / 5);
        assert!(TcpStream::connect(server.address).is_err());

        upload.write_all(&PDF[PDF.len() - 1..]).unwrap();
        assert_eq!(response(upload).status, 201);
        let (code, output) = server.process.wait();
        assert_eq!(code, 0, "{output}");
    }
}

#[test]
fn second_signal_stops_at_once() {
    let env = Env::new();
    let server = env.serve();
    let _upload = begin_upload(&env, &server);
    server.process.signal("TERM");
    server.process.wait_for("stopping");

    let begin = Instant::now();
    let (code, output) = server.stop();
    assert_eq!(code, 1, "{output}");
    assert!(begin.elapsed() < 3 * SECOND);
}

#[test]
fn signal_before_it_is_ready() {
    let (address, connected) = silent_server();
    let env = Env::with(&s3_config(address));
    let process = env.start();
    // `Core::check` is waiting for an answer.
    connected.recv_timeout(30 * SECOND).unwrap();

    let begin = Instant::now();
    process.signal("TERM");
    let (code, output) = process.wait();
    assert_eq!(code, 0, "{output}");
    assert!(begin.elapsed() < 3 * SECOND);
    assert!(!output.contains("ready"), "{output}");
}

#[test]
fn port_in_use() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap().to_string();
    let env = Env::with(&CONFIG.replace("127.0.0.1:0", &address));
    let (code, output) = env.start().wait();
    assert_eq!(code, 1, "{output}");
    assert!(output.contains(&format!("cannot listen at {address}")));
}

#[test]
fn storage_not_reachable() {
    let s3 = format!("127.0.0.1:{}", free_port()).parse().unwrap();
    let listen = format!("127.0.0.1:{}", free_port());
    let mut env = Env::with(&s3_config(s3).replace("127.0.0.1:0", &listen));
    // The client of S3 logs a lot, but must not log its keys.
    env.set("RUST_LOG", "trace");
    let mut process = env.start();
    while process.try_wait().is_none() {
        assert!(TcpStream::connect(&listen).is_err(), "the port is open");
        sleep(SECOND / 50);
    }
    let (code, output) = process.wait();
    assert_eq!(code, 1, "{output}");
    assert!(output.contains(r#"error: the storage failed: storage "main" is not available"#));
    assert!(output.contains(r#""level":"DEBUG""#), "{output}");
    let retry = "the storage failed, trying again";
    let line = output.lines().find(|line| line.contains(retry)).unwrap();
    assert!(line.contains(r#""storage":"main""#), "{line}");
    assert!(output.contains("moxyd.storage.retries"), "{output}");
    for secret in S3_KEYS {
        assert!(!output.contains(secret), "{secret} in:\n{output}");
    }
}

#[test]
fn wrong_encryption_key() {
    let mut env = Env::new();
    // Nothing is written by a check.
    assert_eq!(env.run(&["config", "check", "--connect"]).code, 0);
    assert!(files(&env.path("storage")).is_empty());
    assert_eq!(env.serve().stop().0, 0);

    env.set("MASTER_KEY", SECRETS[2].1);
    let message = "encryption key 1 is not the one that was used in this storage";
    let (code, output) = env.start().wait();
    assert_eq!(code, 1, "{output}");
    assert!(output.contains(message), "{output}");
    let err = env.error(1, &["config", "check", "--connect"]);
    assert!(err.contains(message), "{err}");
}

#[test]
fn ping() {
    let port = free_port();
    let env = Env::with(&CONFIG.replace("127.0.0.1:0", &format!("0.0.0.0:{port}")));
    assert!(env.error(1, &["ping"]).contains("no answer"));

    let server = env.serve();
    let output = env.run(&["ping"]);
    assert_eq!((output.code, &*output.stdout, &*output.stderr), (0, "", ""));
    drop(server);

    let (address, _connected) = silent_server();
    let env = Env::with(&CONFIG.replace("127.0.0.1:0", &address.to_string()));
    let begin = Instant::now();
    env.error(1, &["ping"]);
    assert!(begin.elapsed() < 5 * SECOND);
}

/// What cannot be seen in the line of the request alone.
#[test]
fn logs_of_uploads() {
    let limits = "limits: { file_uploads: 1 }\nbuckets:\n";
    let env = Env::with(&CONFIG.replacen("buckets:\n", limits, 1));
    let server = env.serve();
    let line = |text: &str| -> serde_json::Value {
        serde_json::from_str(&server.process.wait_for(text)).unwrap()
    };

    let url = env.token(&["write", "family", "files", "--url"]);
    let uploaded = server.upload(&url, PDF);
    let stored = line("stored an upload");
    let object = format!("family/files/{}", uploaded["id"].as_str().unwrap());
    assert_eq!(stored["object"], *object);
    assert_eq!(stored["size"], PDF.len());

    // There is no place for a second one.
    let first = begin_upload(&env, &server);
    let url = env.token(&["write", "family", "files", "--url"]);
    assert_eq!(server.request("POST", &url, "", PDF).status, 503);
    assert_eq!(line("too busy")["limit"], "limits.file_uploads");
    assert_eq!(line(r#""error.type":"busy""#)["level"], "INFO");

    drop(first);
    assert_eq!(line("the upload was interrupted")["level"], "INFO");
}

/// Otherwise the log would not have it at all.
#[test]
fn request_without_a_response() {
    let env = Env::new();
    let server = env.serve();
    let url = env.token(&["write", "family", "images", "--url"]);
    // Large enough to take a while.
    let photo = include_bytes!("../../../moxyd_image/testdata/smooth.jpg");
    let uploaded = server.upload(&url, photo);
    let url = env.token(&["url", uploaded["url_template"].as_str().unwrap()]);
    let url = url.replace("{variant}", "preview");

    let mut client = server.connect();
    let head = head("GET", &url, "", 0);
    client.write_all(head.as_bytes()).unwrap();
    sleep(SECOND / 50);
    drop(client);
    let line = server.process.wait_for("request without a response");
    assert!(line.contains(r#""error.type":"disconnected""#), "{line}");
    assert!(line.contains("/preview"), "{line}");
}

/// Everything secret of a test, in everything that `serve` writes.
#[test]
fn no_secrets_in_logs() {
    let mut env = Env::new();
    env.set("RUST_LOG", "trace");
    let server = env.serve();
    let mut secrets: Vec<String> = SECRETS.map(|(_, secret)| secret.into()).into();

    let url = env.token(&["write", "family", "files", "--url"]);
    let uploaded = server.upload(&url, PDF);
    let orig = uploaded["orig"].as_str().unwrap();
    let write_token = url.split_once("token=").unwrap().1;
    let read_token = env.token(&["read", "family"]);
    let signed = env.token(&["url", orig]);
    let signature = signed.split_once("sig=").unwrap().1;

    let cookie = |token: &str| format!("Cookie: moxyd_token={token}\r\n");
    let bearer = format!("Authorization: Bearer {read_token}\r\nReferer: {signed}\r\n");
    let wrong = signed.replace("sig=", "sig=A");
    for (url, headers, status) in [
        (orig, cookie(&read_token), 200),
        (&signed, String::new(), 200),
        (&wrong, String::new(), 401),
        // Not for reading.
        (orig, cookie(write_token), 401),
        (orig, bearer, 401),
    ] {
        assert_eq!(server.get(url, &headers).status, status, "{url}");
    }
    secrets.extend([write_token, &read_token, signature].map(Into::into));
    // Also only the last part, in case that a token was cut.
    let ends = [write_token, &read_token].map(|token| token.rsplit_once('.').unwrap().1);
    secrets.extend(ends.map(Into::into));

    let (code, output) = server.stop();
    assert_eq!(code, 0);
    for level in ["DEBUG", "TRACE"] {
        let level = format!(r#""level":"{level}""#);
        assert!(output.contains(&level), "{output}");
    }
    for secret in secrets {
        assert!(!output.contains(&secret), "{secret} in:\n{output}");
    }
}
