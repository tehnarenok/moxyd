//! A span and a log line for every request.
//!
//! Never with the query, which can contain a token or a signature, and never
//! with headers. Written by hand, because ready layers record the query.

use std::time::Instant;

use axum::{
    extract::Request,
    http::{HeaderMap, HeaderName},
    middleware::Next,
    response::Response,
};
use moxyd_proxy::PING;
use opentelemetry::{global, propagation::Extractor, trace::TraceContextExt};
use tracing::{Instrument, Span, field::Empty};
use tracing_opentelemetry::OpenTelemetrySpanExt;

/// For `axum::middleware::from_fn`.
pub async fn observe(request: Request, next: Next) -> Response {
    let begin = Instant::now();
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
    );
    continue_trace(&span, request.headers());

    async {
        let response = next.run(request).await;

        let status = response.status();
        let span = Span::current();
        // The export writes an unsigned number as text.
        span.record("http.response.status_code", i64::from(status.as_u16()));
        if status.is_server_error() {
            span.record("otel.status_code", "ERROR");
        }
        tracing::info!(
            http.request.method = %method,
            url.path = path,
            http.response.status_code = status.as_u16(),
            duration_ms = u64::try_from(begin.elapsed().as_millis()).unwrap_or(u64::MAX),
            "request"
        );
        response
    }
    .instrument(span.clone())
    .await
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
