//! Errors of this crate, and how errors look for a client.

use axum::{
    body::Body,
    http::{
        HeaderValue, StatusCode,
        header::{ALLOW, CACHE_CONTROL, CONTENT_RANGE, CONTENT_TYPE, RETRY_AFTER},
    },
    response::{IntoResponse, Response},
};
use serde::Serialize;

pub type Result<T, E = Error> = std::result::Result<T, E>;

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum Error {
    /// Only returned by `Proxy::new`.
    #[error("invalid config: {0}")]
    InvalidConfig(String),
}

/// In the extensions of a response with an error: the same as `error` in its JSON.
/// For logs and metrics.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ErrorCode(pub &'static str);

/// In seconds.
const RETRY_AFTER_SECS: &str = "5";

/// A response with an error. `error` is stable, `message` is for people. Neither
/// is ever the text of an inner error.
#[derive(Clone, Debug)]
pub struct Refusal {
    status: StatusCode,
    error: &'static str,
    message: &'static str,
    /// What only some errors have.
    header: Option<(axum::http::HeaderName, HeaderValue)>,
}

#[derive(Serialize)]
struct Json {
    error: &'static str,
    message: &'static str,
}

impl Refusal {
    const fn new(status: StatusCode, error: &'static str, message: &'static str) -> Self {
        Self {
            status,
            error,
            message,
            header: None,
        }
    }

    pub const NOT_FOUND: Self = Self::new(StatusCode::NOT_FOUND, "not_found", "not found");
    pub const REPEATED_TOKEN: Self = Self::new(
        StatusCode::BAD_REQUEST,
        "bad_request",
        "`token` is repeated",
    );
    pub const MULTIPART: Self = Self::new(
        StatusCode::UNSUPPORTED_MEDIA_TYPE,
        "type_not_allowed",
        "send the file itself as the body, not a form with `multipart/form-data`",
    );
    pub const ENCODED: Self = Self::new(
        StatusCode::UNSUPPORTED_MEDIA_TYPE,
        "type_not_allowed",
        "send the file without `Content-Encoding`",
    );
    pub const INTERNAL: Self = Self::new(
        StatusCode::INTERNAL_SERVER_ERROR,
        "internal",
        "internal error",
    );

    pub fn busy() -> Self {
        Self {
            header: Some((RETRY_AFTER, HeaderValue::from_static(RETRY_AFTER_SECS))),
            ..Self::new(
                StatusCode::SERVICE_UNAVAILABLE,
                "busy",
                "too busy, try again later",
            )
        }
    }

    pub fn method_not_allowed(allow: HeaderValue) -> Self {
        Self {
            header: Some((ALLOW, allow)),
            ..Self::new(
                StatusCode::METHOD_NOT_ALLOWED,
                "method_not_allowed",
                "this URL does not support this method",
            )
        }
    }
}

impl From<moxyd_core::Error> for Refusal {
    /// No `_` arm: a new error must get a status here.
    fn from(err: moxyd_core::Error) -> Self {
        use moxyd_core::Error as Core;

        match err {
            Core::BadRequest(reason) => {
                tracing::debug!(reason, "bad request");
                Self::new(
                    StatusCode::BAD_REQUEST,
                    "bad_request",
                    "the request is not valid",
                )
            }
            Core::Unauthorized(reason) => {
                // Never holds a token or a signature.
                let reason = reason.map(|reason| reason.to_string());
                tracing::debug!(reason, "no valid credentials");
                Self::new(
                    StatusCode::UNAUTHORIZED,
                    "unauthorized",
                    "no valid credentials",
                )
            }
            Core::Forbidden => Self::new(
                StatusCode::FORBIDDEN,
                "forbidden",
                "the credentials do not allow this",
            ),
            Core::NotFound => Self::NOT_FOUND,
            Core::AlreadyUsed => Self::new(
                StatusCode::CONFLICT,
                "already_used",
                "the token was already used, ask for a new one",
            ),
            Core::Timeout => Self::new(
                StatusCode::REQUEST_TIMEOUT,
                "timeout",
                "the upload took too long",
            ),
            Core::TooLarge => Self::new(
                StatusCode::PAYLOAD_TOO_LARGE,
                "too_large",
                "the file or the image is too large",
            ),
            Core::TypeNotAllowed => Self::new(
                StatusCode::UNSUPPORTED_MEDIA_TYPE,
                "type_not_allowed",
                "this type of file is not allowed",
            ),
            Core::RangeNotSatisfiable { size } => Self {
                header: HeaderValue::try_from(format!("bytes */{size}"))
                    .ok()
                    .map(|value| (CONTENT_RANGE, value)),
                ..Self::new(
                    StatusCode::RANGE_NOT_SATISFIABLE,
                    "range_not_satisfiable",
                    "the range starts beyond the end of the file",
                )
            },
            Core::InvalidImage(_) => Self::new(
                StatusCode::UNPROCESSABLE_ENTITY,
                "invalid_image",
                "the image is damaged",
            ),
            // Usually nobody receives it.
            Core::Input(_) => Self::new(
                StatusCode::BAD_REQUEST,
                "bad_request",
                "the upload was interrupted",
            ),
            Core::Busy => Self::busy(),
            // Already logged.
            Core::Storage(_) | Core::Encode(_) => Self::INTERNAL,
            err @ Core::InvalidConfig(_) => {
                tracing::error!(error = &err as &dyn std::error::Error, "unexpected error");
                Self::INTERNAL
            }
        }
    }
}

impl IntoResponse for Refusal {
    fn into_response(self) -> Response {
        let json = Json {
            error: self.error,
            message: self.message,
        };
        let body = serde_json::to_vec(&json).unwrap_or_default();

        let mut response = Response::new(Body::from(body));
        *response.status_mut() = self.status;
        response.extensions_mut().insert(ErrorCode(self.error));
        let headers = response.headers_mut();
        headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
        headers.insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
        headers.extend(self.header);
        response
    }
}
