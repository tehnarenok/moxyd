//! What a backend sees of its calls in its log and its traces, and that moxyd can
//! go on with the trace.

mod support;

use std::{
    io,
    sync::{Arc, Mutex},
};

use moxyd_sdk::{Area, Error, MediaType};
use opentelemetry::trace::{SpanKind, TracerProvider as _};
use opentelemetry_sdk::{
    propagation::TraceContextPropagator,
    trace::{InMemorySpanExporter, SdkTracerProvider, SpanData},
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
};
use tracing::level_filters::LevelFilter;
use tracing_subscriber::{fmt::MakeWriter, prelude::*};

const STORED: &str = r#"{"id":"01a2a995-da60-7000-8000-000000000001","content_type":"text/plain","size":4,"orig":"x"}"#;

#[derive(Clone, Default)]
struct Log(Arc<Mutex<Vec<u8>>>);

impl io::Write for Log {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(data);
        Ok(data.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl MakeWriter<'_> for Log {
    type Writer = Self;

    fn make_writer(&self) -> Self {
        self.clone()
    }
}

/// Answers one connection after the other, `None` closes it. Returns the requests.
async fn serve(
    answers: Vec<Option<(&'static str, &'static str)>>,
) -> (Area, Arc<Mutex<Vec<String>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("http://{}", listener.local_addr().unwrap());
    let requests = Arc::new(Mutex::new(Vec::new()));
    let received = requests.clone();
    tokio::spawn(async move {
        for answer in answers {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut data = vec![0; 4096];
            let size = stream.read(&mut data).await.unwrap();
            let text = String::from_utf8_lossy(&data[..size]).into_owned();
            received.lock().unwrap().push(text);
            if let Some((status, body)) = answer {
                let size = body.len();
                let text = format!(
                    "HTTP/1.1 {status}\r\nContent-Length: {size}\r\nConnection: close\r\n\r\n{body}"
                );
                stream.write_all(text.as_bytes()).await.unwrap();
            }
        }
    });
    let moxyd = support::moxyd(|settings| settings.endpoint = Some(endpoint));
    let bucket = moxyd.bucket("my-bucket").unwrap();
    (bucket.tenant_value("users", "1").unwrap(), requests)
}

fn attribute(span: &SpanData, name: &str) -> String {
    let found = span
        .attributes
        .iter()
        .find(|found| found.key.as_str() == name);
    found
        .map(|found| found.value.to_string())
        .unwrap_or_default()
}

/// One test, because the propagator is one of the whole process.
#[tokio::test]
async fn calls() {
    let exporter = InMemorySpanExporter::default();
    let provider = SdkTracerProvider::builder()
        .with_simple_exporter(exporter.clone())
        .build();
    opentelemetry::global::set_text_map_propagator(TraceContextPropagator::new());
    let log = Log::default();
    let text = tracing_subscriber::fmt::layer()
        .with_ansi(false)
        .with_writer(log.clone())
        .with_filter(LevelFilter::TRACE);
    let traces = tracing_opentelemetry::layer().with_tracer(provider.tracer("test"));
    let _guard = tracing_subscriber::registry()
        .with(traces)
        .with(text)
        .set_default();

    let (area, requests) = serve(vec![
        Some(("404 Not Found", "")),
        // The connection breaks, then the same again.
        None,
        Some(("201 Created", STORED)),
        Some((
            "415 Unsupported Media Type",
            r#"{"error":"type_not_allowed","message":"m"}"#,
        )),
    ])
    .await;
    let files = MediaType::Files;
    let id = "01a2a995-da60-7000-8000-000000000001".parse().unwrap();
    let object = area.object(files, id).unwrap();
    assert!(!object.exists().await.unwrap());
    let upload = area.upload(files);
    upload.clone().send_bytes("text".into()).await.unwrap();
    let err = upload.send_bytes("text".into()).await.unwrap_err();
    assert!(matches!(err, Error::Refused(_)));

    let object = format!("my-bucket/users/1/files/{id}");
    let mut spans = exporter.get_finished_spans().unwrap();
    // Those of `hyper` and others.
    spans.retain(|span| span.name.starts_with("moxyd "));
    let expected = [
        ("moxyd exists", &*object, "404", ""),
        ("moxyd upload", &object, "201", ""),
        ("moxyd upload", "", "415", "type_not_allowed"),
    ];
    assert_eq!(spans.len(), expected.len());
    for (span, (name, object, status, error)) in spans.iter().zip(expected) {
        assert_eq!((&*span.name, &span.span_kind), (name, &SpanKind::Client));
        assert_eq!(attribute(span, "place"), "my-bucket/users/1");
        assert_eq!(attribute(span, "object"), object);
        assert_eq!(attribute(span, "http.response.status_code"), status);
        assert_eq!(attribute(span, "error.type"), error);
    }

    // Both attempts belong to one call.
    let requests = requests.lock().unwrap().clone();
    for (request, span) in requests.iter().zip([0, 1, 1, 2]) {
        let context = &spans[span].span_context;
        let (trace, span) = (context.trace_id(), context.span_id());
        let header = format!("traceparent: 00-{trace}-{span}-01\r\n");
        assert!(request.contains(&header), "{header} {request}");
    }

    let log = String::from_utf8(log.0.lock().unwrap().clone()).unwrap();
    let own: Vec<_> = log
        .lines()
        .filter(|line| line.contains("moxyd_sdk"))
        .collect();
    for (line, expected) in own.iter().zip([
        &["DEBUG", "\"missing\"", &object][..],
        &["WARN", "sending the upload again"],
        &["DEBUG", "\"stored\"", &object],
        &[
            "DEBUG",
            "asking moxyd has failed",
            "type_not_allowed",
            "my-bucket/users/1",
        ],
    ]) {
        for text in expected {
            assert!(line.contains(text), "{text}: {line}");
        }
    }
    assert_eq!(own.len(), 4, "{own:#?}");
    // Of no crate, at any level.
    for secret in ["token=", "sig=", "v1.backend-1", support::SECRET] {
        assert!(!log.contains(secret), "{secret}: {log}");
    }
}
