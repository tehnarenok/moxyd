//! A span and a line in the log for every call that asks moxyd. See `SPEC.md`,
//! section 7.
//!
//! Never the URL, which has a token or a signature. An error is only at `debug`,
//! because the caller gets it and decides what it means.

use std::time::Instant;

use moxyd_types::ObjectId;
use reqwest::{Method, RequestBuilder, StatusCode};
use tracing::{Span, debug, field::Empty, info_span};

use crate::{Area, error::Error};

/// One call of the backend. It can need more than one request.
pub struct Call {
    name: &'static str,
    place: Option<String>,
    object: Option<String>,
    span: Span,
    begin: Instant,
}

impl Call {
    pub fn start(name: &'static str, method: &Method, place: Option<&Area>) -> Self {
        let place = place.map(ToString::to_string);
        let span = info_span!(
            "moxyd",
            otel.name = format!("moxyd {name}"),
            otel.kind = "client",
            otel.status_code = Empty,
            place,
            object = Empty,
            http.request.method = %method,
            http.response.status_code = Empty,
            error.type = Empty,
        );
        Self {
            name,
            place,
            object: None,
            span,
            begin: Instant::now(),
        }
    }

    /// As in the log of moxyd.
    pub fn set_object(&mut self, object: &ObjectId) {
        let object = object.to_string();
        self.span.record("object", &object);
        self.object = Some(object);
    }

    /// For the work.
    pub fn span(&self) -> Span {
        self.span.clone()
    }

    /// `answer` is only for the log.
    pub fn finish(self, result: Result<&str, &Error>) {
        let Self {
            name: call,
            place,
            object,
            span,
            begin,
        } = self;
        let duration_ms = begin.elapsed().as_secs_f64() * 1000.0;
        let _entered = span.enter();
        match result {
            Ok(answer) => debug!(call, answer, place, object, duration_ms, "asked moxyd"),
            Err(err) => {
                let error_type = error_type(err);
                span.record("error.type", error_type);
                span.record("otel.status_code", "ERROR");
                debug!(
                    call,
                    error.type = error_type,
                    error = err as &dyn std::error::Error,
                    place,
                    object,
                    duration_ms,
                    "asking moxyd has failed"
                );
            }
        }
    }
}

/// Within the span of a call.
pub fn answered(status: StatusCode) {
    let status = i64::from(status.as_u16());
    Span::current().record("http.response.status_code", status);
}

fn error_type(err: &Error) -> &str {
    match err {
        // The one of moxyd.
        Error::Refused(refusal) => &refusal.error,
        Error::Busy => "busy",
        Error::Body(_) => "body",
        Error::Request(_) => "request",
        _ => "not_sent",
    }
}

/// Within the span of a call: moxyd goes on with its trace.
#[cfg(feature = "otel")]
pub fn continued(request: RequestBuilder) -> RequestBuilder {
    use opentelemetry::{global, propagation::Injector};
    use reqwest::header::{HeaderMap, HeaderName, HeaderValue};
    use tracing_opentelemetry::OpenTelemetrySpanExt;

    struct Headers(HeaderMap);

    impl Injector for Headers {
        fn set(&mut self, key: &str, value: String) {
            if let (Ok(key), Ok(value)) = (HeaderName::try_from(key), HeaderValue::try_from(value))
            {
                self.0.insert(key, value);
            }
        }
    }

    let mut headers = Headers(HeaderMap::new());
    let context = Span::current().context();
    global::get_text_map_propagator(|propagator| {
        propagator.inject_context(&context, &mut headers);
    });
    request.headers(headers.0)
}

#[cfg(not(feature = "otel"))]
pub fn continued(request: RequestBuilder) -> RequestBuilder {
    request
}
