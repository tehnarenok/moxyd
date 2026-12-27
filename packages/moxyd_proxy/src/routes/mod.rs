//! From a request to a call of `Core`.

mod read;
mod upload;

use std::sync::Arc;

use axum::{
    body::Body,
    extract::{Request, State},
    http::{HeaderMap, HeaderValue, Method, StatusCode, header::ALLOW, request::Parts},
    response::{IntoResponse, Response},
};
use moxyd_auth::{ObjectId, ObjectPath, UploadPath};
use moxyd_core::Unread;

use crate::{
    Shared, cors,
    error::Refusal,
    request::{Lent, Rest, credentials, drain, inside_moxyd},
    response::no_store,
};

/// Tells whether moxyd is running. Not under `/moxyd`: it need not be public.
pub const PING: &str = "/ping";

pub async fn handle(State(shared): State<Arc<Shared>>, request: Request) -> Response {
    let (parts, body) = request.into_parts();
    let (body, returned) = Lent::new(body);

    let (response, rest) = match route(&shared, &parts, body).await {
        Ok(Answer { response, unread }) => (response, unread.map(Rest::Repeated)),
        Err(refusal) => (refusal.into_response(), Some(Rest::Refused)),
    };
    if let Some(rest) = rest {
        // Not awaited: the client gets the response at once.
        tokio::spawn(drain(returned, expects_continue(&parts.headers), rest));
    }
    response
}

struct Answer {
    response: Response,
    /// Of an upload whose body was not needed.
    unread: Option<Unread>,
}

impl From<Response> for Answer {
    fn from(response: Response) -> Self {
        Self {
            response,
            unread: None,
        }
    }
}

/// `body` is dropped by everything but an upload.
async fn route(shared: &Shared, parts: &Parts, body: Lent) -> Result<Answer, Refusal> {
    let path = parts.uri.path();
    let moxyd_path = inside_moxyd(path);
    let is_read = matches!(parts.method, Method::GET | Method::HEAD);

    if parts.method == Method::OPTIONS {
        return Ok(options(parts, allowed(path, moxyd_path)).into());
    }
    if path == PING && is_read {
        return Ok(no_store(StatusCode::OK, "pong").into());
    }

    if let Some(path) = moxyd_path {
        if parts.method == Method::POST
            && let Ok(path) = UploadPath::parse(path)
        {
            return upload::upload(shared, parts, &path, body).await;
        }
        if is_read && let Ok(path) = ObjectPath::parse(path) {
            return Ok(read::read(shared, parts, &path).await?.into());
        }
        if parts.method == Method::HEAD
            && let Ok(object) = ObjectPath::parse_unnamed(path)
        {
            return Ok(exists(shared, parts, &object).await?.into());
        }
    }

    match allowed(path, moxyd_path) {
        methods if methods.is_empty() => Err(Refusal::NOT_FOUND),
        methods => Err(Refusal::method_not_allowed(allow(methods))),
    }
}

/// Only by `_meta`, so there is nothing to cache.
async fn exists(shared: &Shared, parts: &Parts, object: &ObjectId) -> Result<Response, Refusal> {
    let credentials = collect_credentials(shared, parts)?;
    match shared.core.exists(object, &credentials).await? {
        true => Ok(no_store(StatusCode::OK, Body::empty())),
        false => Err(Refusal::NOT_FOUND),
    }
}

/// Never asks `Core`. The headers of a preflight come from the layer for CORS.
fn options(parts: &Parts, methods: Vec<&'static str>) -> Response {
    let mut response = no_store(StatusCode::NO_CONTENT, Body::empty());
    if !cors::is_preflight(&parts.method, &parts.headers) {
        response.headers_mut().insert(ALLOW, allow(methods));
    }
    response
}

/// What a path supports. Empty if it does not exist. One path can be several
/// things: a tenant can be called `images`, and its value can be a UUID.
fn allowed(path: &str, moxyd_path: Option<&str>) -> Vec<&'static str> {
    let moxyd_path = moxyd_path.unwrap_or_default();
    let is_object = path == PING || ObjectPath::parse(moxyd_path).is_ok();
    let methods = [
        ("GET", is_object),
        (
            "HEAD",
            is_object || ObjectPath::parse_unnamed(moxyd_path).is_ok(),
        ),
        ("POST", UploadPath::parse(moxyd_path).is_ok()),
    ];
    let methods = methods.into_iter();
    methods
        .filter_map(|(method, allowed)| allowed.then_some(method))
        .collect()
}

fn allow(mut methods: Vec<&'static str>) -> HeaderValue {
    methods.push("OPTIONS");
    HeaderValue::try_from(methods.join(", ")).unwrap_or(HeaderValue::from_static("OPTIONS"))
}

fn collect_credentials<'a>(
    shared: &Shared,
    parts: &'a Parts,
) -> Result<moxyd_core::Credentials<'a>, Refusal> {
    let query = parts.uri.query().unwrap_or_default();
    credentials(query, &parts.headers, &shared.config.cookie)
}

fn expects_continue(headers: &HeaderMap) -> bool {
    headers
        .get(axum::http::header::EXPECT)
        .is_some_and(|value| value.as_bytes().eq_ignore_ascii_case(b"100-continue"))
}
