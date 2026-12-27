//! Headers and bodies of successful responses.

mod caching;

use std::{collections::BTreeMap, panic::AssertUnwindSafe, sync::Arc};

use axum::{
    body::Body,
    extract::{Request, State},
    http::{
        HeaderMap, HeaderValue, StatusCode,
        header::{
            ACCEPT_RANGES, CACHE_CONTROL, CONTENT_DISPOSITION, CONTENT_LENGTH, CONTENT_RANGE,
            CONTENT_TYPE, REFERRER_POLICY, X_CONTENT_TYPE_OPTIONS,
        },
    },
    middleware::Next,
    response::{IntoResponse, Response},
};
use futures::{FutureExt, stream};
use moxyd_auth::{ObjectPath, UrlName, Urls};
use moxyd_core::{MediaInfo, MediaType, OutputFormat, Read, Uploaded};
use serde::Serialize;

pub use caching::CacheHeaders;

use crate::{Shared, error::Refusal};

const UNKNOWN_TYPE: HeaderValue = HeaderValue::from_static("application/octet-stream");

/// Around all routes, so that errors have these headers too.
pub async fn add_common_headers(
    State(shared): State<Arc<Shared>>,
    request: Request,
    next: Next,
) -> Response {
    let cors = shared
        .cors
        .request(request.uri().path(), request.method(), request.headers());
    // Otherwise the connection would be closed without a response.
    let response = AssertUnwindSafe(next.run(request)).catch_unwind().await;
    let mut response = response.unwrap_or_else(|panic| {
        let text = panic
            .downcast_ref::<&str>()
            .copied()
            .or_else(|| panic.downcast_ref::<String>().map(String::as_str));
        tracing::error!(text, "a request caused a panic");
        Refusal::INTERNAL.into_response()
    });

    let headers = response.headers_mut();
    cors.add_headers(headers);
    headers.insert(X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
    headers.insert(REFERRER_POLICY, HeaderValue::from_static("no-referrer"));
    response
}

/// Never stored by anyone.
pub fn no_store(status: StatusCode, body: impl Into<Body>) -> Response {
    let mut response = Response::new(body.into());
    *response.status_mut() = status;
    let headers = response.headers_mut();
    headers.insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

pub fn not_modified(caching: CacheHeaders, etag: &str) -> Response {
    // Not `Body::empty()`: axum would add `Content-Length: 0`, and a cache could
    // believe that this is the size of the file.
    let body = Body::from_stream(stream::empty::<Result<bytes::Bytes, axum::Error>>());
    let mut response = Response::new(body);
    *response.status_mut() = StatusCode::NOT_MODIFIED;
    caching.add(response.headers_mut(), etag);
    response
}

/// 200, or 206 if a range was asked for. The body is not collected.
pub fn content(path: &ObjectPath, caching: CacheHeaders, read: Read, partial: bool) -> Response {
    let mut headers = HeaderMap::new();
    caching.add(&mut headers, &read.etag);
    headers.insert(
        CONTENT_TYPE,
        HeaderValue::from_str(&read.content_type).unwrap_or(UNKNOWN_TYPE),
    );
    headers.insert(CONTENT_LENGTH, (read.range.end - read.range.start).into());

    if path.name == UrlName::Orig {
        headers.insert(ACCEPT_RANGES, HeaderValue::from_static("bytes"));
        insert(&mut headers, CONTENT_DISPOSITION, disposition(path, &read));
    }
    // An empty range cannot be written down. Only an empty file has one.
    let partial = partial && !read.range.is_empty();
    if partial {
        let (first, last) = (read.range.start, read.range.end - 1);
        let value = format!("bytes {first}-{last}/{}", read.size);
        insert(&mut headers, CONTENT_RANGE, value);
    }

    let mut response = Response::new(Body::from_stream(read.body));
    *response.status_mut() = match partial {
        true => StatusCode::PARTIAL_CONTENT,
        false => StatusCode::OK,
    };
    *response.headers_mut() = headers;
    response
}

fn disposition(path: &ObjectPath, read: &Read) -> String {
    let kind = match read.media {
        MediaType::Files => "attachment",
        MediaType::Images => "inline",
    };
    let id = path.object.id.hyphenated();
    match read.extension {
        Some(extension) => format!("{kind}; filename=\"{id}.{extension}\""),
        None => format!("{kind}; filename=\"{id}\""),
    }
}

/// `value` is made of our own names and numbers, which always fit.
fn insert(headers: &mut HeaderMap, name: axum::http::HeaderName, value: String) {
    if let Ok(value) = HeaderValue::try_from(value) {
        headers.insert(name, value);
    }
}

#[derive(Serialize)]
struct UploadedJson<'a> {
    id: String,
    content_type: &'a str,
    size: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    orig: Option<String>,
    #[serde(flatten)]
    image: Option<ImageJson<'a>>,
}

#[derive(Serialize)]
struct ImageJson<'a> {
    width: u32,
    height: u32,
    url_template: String,
    variants: BTreeMap<&'a str, VariantJson>,
}

#[derive(Serialize)]
struct VariantJson {
    formats: Vec<&'static str>,
}

pub fn uploaded(urls: &Urls, uploaded: &Uploaded) -> Result<Response, Refusal> {
    let object = &uploaded.object;
    let url = |name| {
        let url = urls.build(object, name);
        url.map(|url| url.as_str().to_owned()).map_err(|err| {
            let error = &err as &dyn std::error::Error;
            tracing::error!(?object, error, "stored, but it has no URL");
            Refusal::INTERNAL
        })
    };

    let image = match &uploaded.info {
        MediaInfo::Image {
            width,
            height,
            variants,
        } => Some(ImageJson {
            width: *width,
            height: *height,
            url_template: url(UrlName::Template)?,
            variants: variants
                .iter()
                .map(|variant| {
                    let formats = variant.formats.iter().copied().map(format_name).collect();
                    (variant.name.as_str(), VariantJson { formats })
                })
                .collect(),
        }),
        // A new kind of media has at least what all have.
        _ => None,
    };
    let json = UploadedJson {
        id: object.id.hyphenated().to_string(),
        content_type: uploaded.content_type,
        size: uploaded.size,
        orig: uploaded
            .serves_orig
            .then(|| url(UrlName::Orig))
            .transpose()?,
        image,
    };
    let json = serde_json::to_vec(&json).map_err(|err| {
        let error = &err as &dyn std::error::Error;
        tracing::error!(?object, error, "stored, but there is no JSON");
        Refusal::INTERNAL
    })?;

    let mut response = no_store(StatusCode::CREATED, json);
    let headers = response.headers_mut();
    headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
    Ok(response)
}

/// In URLs and JSON, and after `image/` in a MIME type.
pub fn format_name(format: OutputFormat) -> &'static str {
    match format {
        OutputFormat::Jpeg => "jpeg",
        OutputFormat::Png => "png",
        OutputFormat::Webp => "webp",
    }
}
