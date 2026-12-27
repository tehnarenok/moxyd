//! A span, a log line and a metric for every request.
//!
//! Never with the query, which can contain a token or a signature, and never
//! with headers. Written by hand, because ready layers record the query.

use std::time::Instant;

use axum::{
    extract::Request,
    http::{HeaderMap, HeaderName, Method},
    middleware::Next,
    response::Response,
};
use moxyd_proxy::{ErrorCode, PING};
use moxyd_types::{
    metric,
    metrics::{Counted, millis},
};
use opentelemetry::{global, propagation::Extractor, trace::TraceContextExt};
use tracing::{Instrument, Span, field::Empty};
use tracing_opentelemetry::OpenTelemetrySpanExt;

/// For `axum::middleware::from_fn`.
pub async fn observe(request: Request, next: Next) -> Response {
    let path = request.uri().path().to_owned();
    if path == PING {
        return next.run(request).await;
    }
    let method = request.method().clone();

    let span = tracing::info_span!(
        "request",
        otel.name = %method,
        otel.kind = "server",
        otel.status_code = Empty,
        http.request.method = %method,
        url.path = path,
        http.response.status_code = Empty,
        error.type = Empty,
    );
    continue_trace(&span, request.headers());

    let running = Running {
        method,
        path,
        begin: Instant::now(),
        is_answered: false,
        _active: Counted::new(|change| metric!(counter.moxyd.request.active = change)),
    };
    async {
        let response = next.run(request).await;
        running.answer(&response);
        response
    }
    .instrument(span.clone())
    .await
}

/// A request without a response. Dropped if there will never be one, because its
/// connection was closed.
struct Running {
    method: Method,
    path: String,
    begin: Instant,
    is_answered: bool,
    _active: Counted,
}

impl Running {
    fn answer(mut self, response: &Response) {
        self.is_answered = true;
        let status = response.status();
        let error = response.extensions().get().map(|ErrorCode(error)| *error);

        let span = Span::current();
        // The export writes an unsigned number as text.
        span.record("http.response.status_code", i64::from(status.as_u16()));
        if status.is_server_error() {
            span.record("otel.status_code", "ERROR");
        }
        self.report(Some(status.as_u16()), error, "request");
    }

    fn report(&self, status: Option<u16>, error: Option<&str>, message: &str) {
        let duration = self.begin.elapsed();
        Span::current().record("error.type", error);
        tracing::info!(
            http.request.method = %self.method,
            url.path = self.path,
            http.response.status_code = status,
            error.type = error,
            duration_ms = u64::try_from(duration.as_millis()).unwrap_or(u64::MAX),
            "{message}"
        );
        metric!(
            histogram.moxyd.request.duration_ms = millis(duration),
            http.request.method = method_name(&self.method),
            http.response.status_code = status,
            error.type = error,
        );
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        if !self.is_answered {
            self.report(None, Some("disconnected"), "request without a response");
        }
    }
}

/// A client can send any name, and each would be a metric of its own.
fn method_name(method: &Method) -> &str {
    match *method {
        Method::GET | Method::HEAD | Method::POST | Method::DELETE | Method::OPTIONS => {
            method.as_str()
        }
        _ => "_OTHER",
    }
}

/// Makes the span a part of the trace of the reverse proxy, if there is one.
fn continue_trace(span: &Span, headers: &HeaderMap) {
    let context =
        global::get_text_map_propagator(|propagator| propagator.extract(&Headers(headers)));
    if context.span().span_context().is_valid() {
        // Fails if traces are not exported, and then nobody needs it.
        let _ = span.set_parent(context);
    }
}

struct Headers<'a>(&'a HeaderMap);

impl Extractor for Headers<'_> {
    fn get(&self, key: &str) -> Option<&str> {
        self.0.get(key)?.to_str().ok()
    }

    fn keys(&self) -> Vec<&str> {
        self.0.keys().map(HeaderName::as_str).collect()
    }
}
