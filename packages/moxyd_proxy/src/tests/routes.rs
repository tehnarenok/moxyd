//! Which path and method does what, credentials, and every error.

use std::{
    fmt::Write,
    sync::{Arc, Mutex},
};

use tracing::{Event, Metadata, Subscriber, field, span};

use super::*;

const ID: &str = "01a2a995-da60-7000-8000-000000000001";

#[tokio::test]
async fn ping() {
    let env = Env::new();
    let ping = |method: &str| {
        let request = Request::builder().method(method).uri("/ping");
        env.send(request.body(Body::empty()).unwrap())
    };
    // No access to the storage.
    env.break_storage();
    let answer = ping("GET").await;
    assert_eq!(
        (answer.status, answer.text().as_str()),
        (StatusCode::OK, "pong")
    );
    answer.assert_common(true);
    let answer = ping("HEAD").await;
    assert_eq!((answer.status, answer.body.len()), (StatusCode::OK, 0));
    let answer = ping("POST").await;
    answer.assert_error(405, "method_not_allowed");
    assert_eq!(answer.header("allow"), "GET, HEAD, OPTIONS");
}

#[tokio::test]
async fn paths_and_methods() {
    let env = Env::new();
    env.break_storage();

    for path in [
        "",
        "/",
        "/safe",
        "/safe/",
        "/safe/_session",
        "/safe/files/",
        "/safe/other",
        "/safe/_default/files",
        "/safe/files/123/_orig",
        &format!("/safe/files/{ID}/"),
        &format!("/safe/files/{ID}/small"),
        &format!("/safe/files/{ID}/%5Forig"),
        &format!("/safe/images/{ID}/%7Bvariant%7D"),
        &format!("/safe/users/1%32/files/{ID}/_orig"),
        &format!("//safe/files/{ID}/_orig"),
        &format!("/safe/files/{}/_orig", ID.to_uppercase()),
    ] {
        for method in ["GET", "POST", "DELETE"] {
            let answer = env.call(method, path, &[]).await;
            answer.assert_error(404, "not_found");
        }
    }

    for (path, others, allow) in [
        ("/safe/files".into(), "GET HEAD PUT DELETE", "POST, OPTIONS"),
        (
            format!("/safe/files/{ID}/_orig"),
            "POST PUT DELETE",
            "GET, HEAD, OPTIONS",
        ),
        (
            format!("/safe/images/{ID}/small.webp"),
            "POST PATCH",
            "GET, HEAD, OPTIONS",
        ),
        (
            format!("/safe/users/1/files/{ID}"),
            "GET POST DELETE",
            "HEAD, OPTIONS",
        ),
        // Also an upload to the value `ID` of a tenant `images`.
        (
            format!("/safe/images/{ID}/images"),
            "PUT",
            "GET, HEAD, POST, OPTIONS",
        ),
    ] {
        for method in others.split(' ') {
            let answer = env.call(method, &path, &[]).await;
            assert_eq!(answer.status, 405, "{method} {path}");
            assert_eq!(answer.header("allow"), allow, "{method} {path}");
            if method != "HEAD" {
                answer.assert_error(405, "method_not_allowed");
            }
        }
        let answer = env.call("OPTIONS", &path, &[]).await;
        assert_eq!(answer.status, 204);
        assert_eq!(answer.header("allow"), allow);
        assert!(answer.body.is_empty());
        answer.assert_common(true);
    }

    // Outside of `/moxyd/`, whatever `with_moxyd` says.
    let public = Env::with(|_, proxy| {
        for bucket in proxy.buckets.values_mut() {
            bucket.public_url.with_moxyd = false;
        }
    });
    for env in [&env, &public] {
        for path in ["/other", "/moxyd", "/moxydx", "/media", ""] {
            for path in [path.into(), format!("{path}/safe/public/files/{ID}/_orig")] {
                if path.is_empty() {
                    continue;
                }
                let request = Request::get(&path).body(Body::empty()).unwrap();
                let answer = env.send(request).await;
                match path.starts_with("/moxyd/") {
                    // Inside: the storage of the first one is broken.
                    true => assert!([404, 500].contains(&answer.status.as_u16())),
                    false => answer.assert_error(404, "not_found"),
                }
            }
        }
    }
    let outside = Request::options("/other").body(Body::empty()).unwrap();
    let answer = env.send(outside).await;
    assert_eq!(answer.status, 204);
    assert_eq!(answer.header("allow"), "OPTIONS");
}

/// Nothing is known to cause one, so this is a route that does.
#[tokio::test]
async fn panics() {
    async fn panic() {
        panic!("a test");
    }
    let env = Env::new();
    let shared = env.proxy.shared.clone();
    let layer = axum::middleware::from_fn_with_state(shared, crate::response::add_common_headers);
    let router = Router::new().fallback(panic).layer(layer);
    let request = request("GET", "/safe/files", &[("origin", SITE)], "");
    let answer = Answer::from(router.oneshot(request).await.unwrap()).await;
    answer.assert_error(500, "internal");
    assert_eq!(answer.header("access-control-allow-origin"), SITE);
    assert!(!answer.text().contains("a test"));
}

#[tokio::test]
async fn existence() {
    let env = Env::new();
    let user = env.stored(SAFE, USER, "files", b"text").await;
    let public = env.stored(SAFE, PUBLIC, "images", png()).await;
    let cookie = env.cookie(SAFE, USER);
    let head = async |path: &str, cookie: &str| {
        let answer = env.call("HEAD", path, &[("cookie", cookie)]).await;
        assert!(answer.body.is_empty());
        answer.assert_common(true);
        answer.status.as_u16()
    };

    assert_eq!(head(&user, &cookie).await, 200);
    assert_eq!(head(&public, "").await, 200);
    assert_eq!(head(&user, "").await, 401);
    assert_eq!(head(&user, &env.cookie(SAFE, "")).await, 403);
    assert_eq!(head(&format!("/safe/public/files/{ID}"), "").await, 404);
    assert_eq!(head(&format!("/other/files/{ID}"), "").await, 404);
    let signed = env.sign(&format!("{user}/_orig"), HOUR);
    let query = signed.split_once('?').unwrap().1;
    assert_eq!(head(&format!("{user}?{query}"), "").await, 401);

    // With its own signature, which is good for nothing else.
    let sign = |path: &str| {
        let object = moxyd_auth::ObjectPath::parse_unnamed(path).unwrap();
        let query = env.signer.sign_exists(&object, HOUR, SystemTime::now());
        query.unwrap()
    };
    let query = sign(&user);
    assert_eq!(head(&format!("{user}?{query}"), "").await, 200);
    assert_eq!(head(&format!("{user}/_orig?{query}"), "").await, 401);
    assert_eq!(head(&format!("{public}?{query}"), "").await, 200);
    let missing = format!("{}/{ID}", user.rsplit_once('/').unwrap().0);
    assert_eq!(head(&format!("{missing}?{query}"), "").await, 401);
    let query = sign(&missing);
    assert_eq!(head(&format!("{missing}?{query}"), "").await, 404);
}

#[tokio::test]
async fn cookies() {
    let env = Env::new();
    let path = env.stored(SAFE, USER, "files", b"text").await + "/_orig";
    let (good, foreign) = (env.cookie(SAFE, USER), env.cookie(SAFE, ""));
    let bad = "moxyd_token=v1.x";
    let get = async |cookies: &[String]| {
        let cookies: Vec<_> = cookies.iter().map(|c| ("cookie", c.as_str())).collect();
        env.get(&path, &cookies).await
    };

    get(&[]).await.assert_error(401, "unauthorized");
    get(&[bad.into()]).await.assert_error(401, "unauthorized");
    let refused = get(&[bad.into(), foreign.clone()]).await;
    refused.assert_error(403, "forbidden");
    // One header or two.
    let both = format!("a=b; {foreign}; {good}");
    assert_eq!(get(&[both]).await.status, 200);
    assert_eq!(get(&[foreign.clone(), good.clone()]).await.status, 200);
    // The fourth counts, the fifth does not.
    let fourth = format!("{bad}; {bad}; {bad}; {good}");
    assert_eq!(get(&[fourth]).await.status, 200);
    let fifth = format!("{bad}; {bad}; {bad}; {bad}; {good}");
    get(&[fifth]).await.assert_error(401, "unauthorized");
    // Only a cookie.
    let token = env.read_token(SAFE, USER);
    let bearer = format!("Bearer {token}");
    let answer = env.get(&path, &[("authorization", &bearer)]).await;
    answer.assert_error(401, "unauthorized");
    let answer = env.get(&format!("{path}?token={token}"), &[]).await;
    answer.assert_error(401, "unauthorized");
}

#[tokio::test]
async fn signatures_and_other_parameters() {
    let env = Env::new();
    let path = env.stored(SAFE, USER, "files", b"text").await + "/_orig";
    let cookie = env.cookie(SAFE, USER);
    let signed = env.sign(&path, HOUR);

    assert_eq!(env.get(&signed, &[]).await.status, 200);
    let more = format!("{signed}&utm_source=x");
    assert_eq!(env.get(&more, &[]).await.status, 200);
    // No fallback to the cookie.
    let answer = env
        .get(&format!("{path}?sig=x"), &[("cookie", &cookie)])
        .await;
    answer.assert_error(401, "unauthorized");
    let answer = env
        .get(&format!("{path}?token=a&token=b"), &[("cookie", &cookie)])
        .await;
    answer.assert_error(400, "bad_request");
}

#[test]
fn every_error() {
    use std::sync::Arc;

    use axum::response::IntoResponse;
    use moxyd_core::Error as Core;

    let secret =
        || Arc::<dyn std::error::Error + Send + Sync>::from(moxyd_core::BoxError::from("secret"));
    for (err, status, name) in [
        (Core::BadRequest("secret"), 400, "bad_request"),
        (Core::Unauthorized(None), 401, "unauthorized"),
        (
            Core::Unauthorized(Some(moxyd_auth::Error::UnknownKey {
                key_id: "secret".into(),
            })),
            401,
            "unauthorized",
        ),
        (Core::Forbidden, 403, "forbidden"),
        (Core::NotFound, 404, "not_found"),
        (Core::Timeout, 408, "timeout"),
        (Core::TooLarge, 413, "too_large"),
        (Core::TypeNotAllowed, 415, "type_not_allowed"),
        (
            Core::RangeNotSatisfiable { size: 7 },
            416,
            "range_not_satisfiable",
        ),
        (Core::InvalidImage(secret()), 422, "invalid_image"),
        (Core::Input(secret()), 400, "bad_request"),
        (Core::Busy, 503, "busy"),
        (Core::AlreadyUsed, 409, "already_used"),
        (Core::Storage(secret()), 500, "internal"),
        (Core::Encode(secret()), 500, "internal"),
        (Core::InvalidConfig("secret".into()), 500, "internal"),
    ] {
        let response = crate::error::Refusal::from(err).into_response();
        assert_eq!(response.status(), status);
        let headers = response.headers().clone();
        assert_eq!(headers["cache-control"], "no-store");
        assert_eq!(headers.contains_key("retry-after"), status == 503);
        let range = headers.get("content-range").map(|v| v.to_str().unwrap());
        assert_eq!(range, (status == 416).then_some("bytes */7"));
        let body = futures::executor::block_on(response.into_body().collect());
        let body = String::from_utf8(body.unwrap().to_bytes().into()).unwrap();
        assert!(body.contains(&format!("\"error\":\"{name}\"")), "{body}");
        assert!(!body.contains("secret"), "{body}");
    }
}

/// Everything that any crate logs, at every level.
#[derive(Clone, Default)]
struct Log(Arc<Mutex<String>>);

struct Fields<'a>(&'a mut String);

impl field::Visit for Fields<'_> {
    fn record_debug(&mut self, field: &field::Field, value: &dyn std::fmt::Debug) {
        writeln!(self.0, "{}={value:?}", field.name()).unwrap();
    }
}

impl Subscriber for Log {
    fn enabled(&self, _: &Metadata<'_>) -> bool {
        true
    }

    fn new_span(&self, attributes: &span::Attributes<'_>) -> span::Id {
        attributes.record(&mut Fields(&mut self.0.lock().unwrap()));
        span::Id::from_u64(1)
    }

    fn record(&self, _: &span::Id, values: &span::Record<'_>) {
        values.record(&mut Fields(&mut self.0.lock().unwrap()));
    }

    fn record_follows_from(&self, _: &span::Id, _: &span::Id) {}

    fn event(&self, event: &Event<'_>) {
        event.record(&mut Fields(&mut self.0.lock().unwrap()));
    }

    fn enter(&self, _: &span::Id) {}

    fn exit(&self, _: &span::Id) {}
}

#[tokio::test]
async fn no_token_in_a_response_or_a_log() {
    let env = Env::new();
    let log = Log::default();
    // With only one subscriber, `tracing` asks the thread that logs first, which
    // can belong to another test, and then never logs from there again.
    let _another = tracing::Dispatch::new(Log::default());
    let _guard = tracing::subscriber::set_default(log.clone());

    let path = env.stored(SAFE, USER, "files", b"text").await + "/_orig";
    let token = env.read_token(SAFE, USER);
    let cookie = format!("moxyd_token={token}");
    // One that is valid, but not for this.
    let signed = env.sign(&path, HOUR);
    let query = signed.split_once('?').unwrap().1;
    let other = env.stored(SAFE, "", "files", b"text").await + "/_orig";
    let upload = env.upload_path(SAFE, USER, "files");
    let write_token = upload.split_once('=').unwrap().1;

    let mut answers = vec![
        env.get(&path, &[("cookie", &cookie)]).await,
        env.get(&other, &[("cookie", &cookie)]).await,
        env.get(&format!("{other}?{query}"), &[]).await,
        env.get(&signed, &[]).await,
        env.get(&path, &[("cookie", &format!("moxyd_token={write_token}"))])
            .await,
        env.call("POST", &format!("/safe/files?token={token}"), &[])
            .await,
        env.call("POST", &format!("/safe/files?token={write_token}"), &[])
            .await,
    ];
    env.break_storage();
    answers.push(env.get(&path, &[("cookie", &cookie)]).await);
    answers.push(env.upload(SAFE, USER, "files", b"text").await);
    env.repair_storage();
    let statuses: Vec<_> = answers.iter().map(|a| a.status.as_u16()).collect();
    assert_eq!(statuses, [200, 403, 401, 200, 401, 401, 403, 500, 500]);

    let mut text = log.0.lock().unwrap().clone();
    assert!(text.contains("no valid credentials"), "{text}");
    for answer in answers {
        write!(text, "{:?}{}", answer.headers, answer.text()).unwrap();
    }
    let signature = |text: &str| text.rsplit(['.', '=']).next().unwrap().to_owned();
    for secret in [&token, write_token, query] {
        assert!(!text.contains(&signature(secret)), "{text}");
    }
}
