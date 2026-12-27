use std::{
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use opentelemetry_proto::tonic::{
    collector::{
        logs::v1::{
            ExportLogsServiceRequest, ExportLogsServiceResponse,
            logs_service_server::{LogsService, LogsServiceServer},
        },
        trace::v1::{
            ExportTraceServiceRequest, ExportTraceServiceResponse,
            trace_service_server::{TraceService, TraceServiceServer},
        },
    },
    trace::v1::Span,
};
use tokio::{net::TcpListener, runtime::Runtime};
use tokio_stream::wrappers::TcpListenerStream;
use tonic::{Request, Response, Status, transport::Server};

use crate::support::*;

const TRACE: &str = "4bf92f3577b34da6a3ce929d0e0e4736";
const PARENT: &str = "00f067aa0ba902b7";

#[derive(Clone, Default)]
struct Collector(Arc<Mutex<Collected>>);

#[derive(Default)]
struct Collected {
    logs: Vec<ExportLogsServiceRequest>,
    traces: Vec<ExportTraceServiceRequest>,
}

#[tonic::async_trait]
impl LogsService for Collector {
    async fn export(
        &self,
        request: Request<ExportLogsServiceRequest>,
    ) -> Result<Response<ExportLogsServiceResponse>, Status> {
        self.0.lock().unwrap().logs.push(request.into_inner());
        Ok(Response::new(Default::default()))
    }
}

#[tonic::async_trait]
impl TraceService for Collector {
    async fn export(
        &self,
        request: Request<ExportTraceServiceRequest>,
    ) -> Result<Response<ExportTraceServiceResponse>, Status> {
        self.0.lock().unwrap().traces.push(request.into_inner());
        Ok(Response::new(Default::default()))
    }
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

#[test]
fn collector_gets_everything() {
    let runtime = Runtime::new().unwrap();
    let collector = Collector::default();
    let listener = runtime.block_on(TcpListener::bind("127.0.0.1:0")).unwrap();
    let address = listener.local_addr().unwrap();
    let server = Server::builder()
        .add_service(LogsServiceServer::new(collector.clone()))
        .add_service(TraceServiceServer::new(collector.clone()))
        .serve_with_incoming(TcpListenerStream::new(listener));
    runtime.spawn(server);

    let mut env = Env::new();
    env.set("OTEL_EXPORTER_OTLP_ENDPOINT", &format!("http://{address}"));
    let moxyd = env.serve();
    let header = format!("traceparent: 00-{TRACE}-{PARENT}-01\r\n");
    let path = "/moxyd/family/files/01a2a995-da60-7000-8000-000000000001/_orig";
    let url = format!("{path}?token=visible");
    assert_eq!(moxyd.get(&url, &header).status, 401);
    assert_eq!(moxyd.get("/ping", &header).status, 200);
    assert_eq!(moxyd.get(path, "").status, 401);
    // At once, so everything is from the last second.
    let (code, output) = moxyd.stop();
    assert_eq!(code, 0, "{output}");

    // Everything of a request is in its line once, with the trace.
    let line = output
        .lines()
        .find(|line| line.contains(r#""message":"request""#))
        .unwrap();
    assert_eq!(line.matches(path).count(), 1, "{line}");
    assert!(line.contains(TRACE), "{line}");
    assert!(!line.contains("span\""), "{line}");

    let collected = collector.0.lock().unwrap();
    let all = format!("{:?} {:?}", collected.logs, collected.traces);
    assert!(!all.contains("visible"), "{all}");
    // As the name of the service.
    assert!(all.contains(r#"StringValue("moxyd")"#), "{all}");
    let logs = format!("{:?}", collected.logs);
    for message in ["moxyd is ready", "request", "moxyd has stopped"] {
        assert!(logs.contains(&format!("{message:?}")), "{message}: {logs}");
    }

    let spans: Vec<&Span> = collected
        .traces
        .iter()
        .flat_map(|request| &request.resource_spans)
        .flat_map(|resource| &resource.scope_spans)
        .flat_map(|scope| &scope.spans)
        .collect();
    // None for `/ping`.
    assert_eq!(spans.len(), 2, "{spans:?}");
    let ids = |span: &Span| (hex(&span.trace_id), hex(&span.parent_span_id));
    assert_eq!(ids(spans[0]), (TRACE.into(), PARENT.into()));
    assert_ne!(ids(spans[1]).0, TRACE);
    assert_eq!(ids(spans[1]).1, "");
    let span = format!("{:?}", spans[0]);
    assert_eq!(spans[0].name, "GET");
    for value in [
        &format!("{path:?}"),
        "http.response.status_code",
        "IntValue(401)",
    ] {
        assert!(span.contains(value), "{value}: {span}");
    }
}

/// Requests are not affected, and the exit is not much later.
#[test]
fn collector_that_does_not_work() {
    let missing = format!("127.0.0.1:{}", free_port()).parse().unwrap();
    let (silent, _connected) = silent_server();
    for address in [missing, silent] {
        let mut env = Env::new();
        env.set("OTEL_EXPORTER_OTLP_ENDPOINT", &format!("http://{address}"));
        let moxyd = env.serve();
        assert_eq!(moxyd.get("/moxyd/a/files", "").status, 405);

        let begin = Instant::now();
        let (code, output) = moxyd.stop();
        assert_eq!(code, 0, "{output}");
        assert!(begin.elapsed() < Duration::from_secs(7), "{output}");
    }
}

#[test]
fn second_signal_does_not_wait_for_the_collector() {
    let (silent, _connected) = silent_server();
    let mut env = Env::new();
    env.set("OTEL_EXPORTER_OTLP_ENDPOINT", &format!("http://{silent}"));
    let moxyd = env.serve();
    moxyd.process.signal("TERM");
    moxyd.process.wait_for("moxyd has stopped");

    let begin = Instant::now();
    let (code, output) = moxyd.stop();
    assert_eq!(code, 1, "{output}");
    assert!(begin.elapsed() < Duration::from_secs(3), "{output}");
}

/// As with `${VAR:-}` in Docker Compose.
#[test]
fn empty_variables() {
    for names in [
        &["OTEL_EXPORTER_OTLP_ENDPOINT"][..],
        &["OTEL_EXPORTER_OTLP_LOGS_ENDPOINT"],
        &["OTEL_EXPORTER_OTLP_TRACES_ENDPOINT"],
        &["OTEL_SERVICE_NAME", "OTEL_LOGS_FILTER"],
        &["STDOUT_LOGS_FILTER"],
        &["RUST_LOG"],
        &["STDOUT_LOGS_FILTER", "RUST_LOG"],
    ] {
        let mut env = Env::new();
        for name in names {
            env.set(name, "");
        }
        // Waits for the line that it is ready, which is at `info`.
        let (code, output) = env.serve().stop();
        assert_eq!(code, 0, "{names:?} {output}");
    }

    let mut env = Env::new();
    env.set("STDOUT_LOGS_FILTER", "");
    env.set("RUST_LOG", "moxyd=error");
    let process = env.start();
    std::thread::sleep(Duration::from_secs(1));
    process.signal("TERM");
    assert_eq!(process.wait(), (0, String::new()));
}

#[test]
fn filters() {
    // Nothing in the output tells the port, or that it is ready.
    let listen = format!("127.0.0.1:{}", free_port());
    let mut env = Env::with(&CONFIG.replace("127.0.0.1:0", &listen));
    env.set("RUST_LOG", "warn");
    let process = env.start();
    let begin = Instant::now();
    while env.run(&["ping"]).code != 0 {
        assert!(begin.elapsed() < Duration::from_secs(30), "not ready");
    }
    process.signal("TERM");
    let (code, output) = process.wait();
    assert_eq!((code, &*output), (0, ""));
}
