use super::*;

const ID: &str = "01a2a995-da60-7000-8000-000000000001";

#[track_caller]
fn assert_cors(answer: &Answer, origin: &str, credentials: bool, vary: bool) {
    assert_eq!(answer.header("access-control-allow-origin"), origin);
    let expected = if credentials { "true" } else { "" };
    let found = answer.header("access-control-allow-credentials");
    assert_eq!(found, expected);
    assert_eq!(answer.header("vary").contains("Origin"), vary);
    if origin.is_empty() {
        let names = answer.headers.keys();
        let cors = names.filter(|name| name.as_str().starts_with("access-control"));
        assert_eq!(cors.count(), 0);
    }
}

#[tokio::test]
async fn origins() {
    let env = Env::new();
    let safe = env.stored(SAFE, PUBLIC, "files", b"text").await + "/_orig";
    let open = env.stored(OPEN, "", "files", b"text").await + "/_orig";
    let unknown = format!("/unknown/files/{ID}/_orig");
    let strict = format!("/strict/files/{ID}/_orig");
    let get = async |path: &str, origin: &str| env.get(path, &[("origin", origin)]).await;

    let answer = get(&safe, SITE).await;
    assert_eq!(answer.status, 200);
    assert_cors(&answer, SITE, true, true);
    assert_eq!(
        answer.header("access-control-expose-headers"),
        "ETag, Content-Range, Retry-After"
    );
    for origin in ["https://evil.com", "null", "https://app.example.com:444"] {
        assert_cors(&get(&safe, origin).await, "", false, true);
    }
    assert_cors(&env.get(&safe, &[]).await, "", false, true);

    assert_cors(&get(&open, "https://evil.com").await, "*", false, false);
    assert_cors(&env.get(&open, &[]).await, "*", false, false);
    assert_cors(&get(&strict, SITE).await, "", false, false);

    // The one of the server, also outside of `/moxyd`.
    let other = "https://other.example.com";
    assert_cors(&get(&unknown, other).await, other, true, true);
    assert_cors(&get(&unknown, SITE).await, "", false, true);
    let ping = Request::get("/ping").header("origin", other);
    let answer = env.send(ping.body(Body::empty()).unwrap()).await;
    assert_cors(&answer, other, true, true);
}

#[tokio::test]
async fn errors_have_the_headers_too() {
    let env = Env::new();
    let upload = env.upload_path(SAFE, "", "files");
    let public = env.stored(SAFE, PUBLIC, "files", b"text").await + "/_orig";
    let missing = format!("/safe/public/files/{ID}/_orig");
    let private = format!("/safe/files/{ID}/_orig");
    for (method, path, header, status) in [
        ("GET", format!("{public}?token=a&token=b"), None, 400),
        ("GET", private, None, 401),
        ("GET", missing, None, 404),
        ("GET", "/safe/what".into(), None, 404),
        ("GET", "/safe/files".into(), None, 405),
        ("GET", public.clone(), Some(("range", "bytes=9-")), 416),
        ("POST", "/safe/files".into(), None, 401),
        (
            "POST",
            upload,
            Some(("content-type", "multipart/form-data")),
            415,
        ),
    ] {
        let headers = [Some(("origin", SITE)), header];
        let headers: Vec<_> = headers.into_iter().flatten().collect();
        let answer = env.call(method, &path, &headers).await;
        assert_eq!(answer.status, status, "{method} {path}");
        assert_cors(&answer, SITE, true, true);
    }
}

#[tokio::test]
async fn preflight() {
    let env = Env::new();
    env.break_storage();
    let ask = async |path: &str, origin: &str| {
        let headers = [
            ("origin", origin),
            ("access-control-request-method", "POST"),
            ("access-control-request-headers", "content-type"),
        ];
        let answer = env.call("OPTIONS", path, &headers).await;
        assert_eq!(answer.status, 204);
        assert!(answer.body.is_empty());
        answer.assert_common(true);
        answer
    };

    for (path, origin, allowed, credentials) in [
        ("/safe/users/1/files?token=a", SITE, SITE, true),
        ("/open/files", "https://evil.com", "*", false),
    ] {
        let answer = ask(path, origin).await;
        assert_cors(&answer, allowed, credentials, credentials);
        for (name, expected) in [
            ("methods", "GET, HEAD, POST"),
            ("headers", "Content-Type, Range, If-None-Match"),
        ] {
            let found = answer.header(&format!("access-control-allow-{name}"));
            assert_eq!(found, expected);
        }
        assert_eq!(answer.header("access-control-max-age"), "3600");
        assert_eq!(answer.header("access-control-expose-headers"), "");
    }
    assert_cors(
        &ask("/safe/files", "https://evil.com").await,
        "",
        false,
        true,
    );
    assert_cors(&ask("/strict/files", SITE).await, "", false, false);
    assert_cors(&ask("/unknown/files", SITE).await, "", false, true);
}
