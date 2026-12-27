use std::{
    collections::{BTreeMap, BTreeSet},
    net::SocketAddr,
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
    common::v1::any_value,
    trace::v1::Span,
};
use tokio::{net::TcpListener, runtime::Runtime};
use tokio_stream::wrappers::TcpListenerStream;
use tonic::{Request, Response, Status};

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

impl Collected {
    fn spans(&self) -> Vec<&Span> {
        self.traces
            .iter()
            .flat_map(|request| &request.resource_spans)
            .flat_map(|resource| &resource.scope_spans)
            .flat_map(|scope| &scope.spans)
            .collect()
    }
}

/// Works as long as the runtime lives.
fn collector() -> (Runtime, Collector, SocketAddr) {
    let runtime = Runtime::new().unwrap();
    let collector = Collector::default();
    let listener = runtime.block_on(TcpListener::bind("127.0.0.1:0")).unwrap();
    let address = listener.local_addr().unwrap();
    let server = tonic::transport::Server::builder()
        .add_service(LogsServiceServer::new(collector.clone()))
        .add_service(TraceServiceServer::new(collector.clone()))
        .serve_with_incoming(TcpListenerStream::new(listener));
    runtime.spawn(server);
    (runtime, collector, address)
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
    let (_runtime, collector, address) = collector();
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

    let mut spans = collected.spans();
    spans.retain(|span| span.name == "GET");
    // None for `/ping`.
    assert_eq!(spans.len(), 2, "{spans:?}");
    let ids = |span: &Span| (hex(&span.trace_id), hex(&span.parent_span_id));
    assert_eq!(ids(spans[0]), (TRACE.into(), PARENT.into()));
    assert_ne!(ids(spans[1]).0, TRACE);
    assert_eq!(ids(spans[1]).1, "");
    let span = format!("{:?}", spans[0]);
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

const PHOTO: &[u8] = include_bytes!("../../../moxyd_image/tests/fixtures/progressive.jpg");

fn spec() -> String {
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/SPEC.md");
    std::fs::read_to_string(path).unwrap()
}

/// `family` with one variant that is made at the upload, and one at the first
/// request.
fn image_config() -> String {
    let variants = "      variants:\n";
    assert_eq!(CONFIG.matches(variants).count(), 1);
    let small = "        small: { width: 32, mode: sync, formats: { \"*\": [webp] } }\n";
    CONFIG.replace(variants, &format!("{variants}{small}"))
}

/// Uploads an image, and reads both variants.
fn upload_and_read(env: &Env, server: &Server) {
    let url = env.token(&["write", "family", "images", "--url"]);
    let answer = server.upload(&url, PHOTO);
    let template = answer["url_template"].as_str().unwrap();
    let url = env.token(&["url", template]);
    for variant in ["small", "preview"] {
        let url = url.replace("{variant}", variant);
        assert_eq!(server.get(&url, "").status, 200);
    }
}

/// The spans of every request are those in the spec.
#[test]
fn spans() {
    let (_runtime, collector, address) = collector();
    let mut env = Env::with(&image_config());
    env.set("OTEL_EXPORTER_OTLP_ENDPOINT", &format!("http://{address}"));
    let server = env.serve();
    upload_and_read(&env, &server);
    assert_eq!(server.stop().0, 0);

    let collected = collector.0.lock().unwrap();
    let mut children = BTreeMap::<_, Vec<&Span>>::new();
    for span in collected.spans() {
        children.entry(&span.parent_span_id).or_default().push(span);
    }
    fn add(
        tree: &mut String,
        spans: &BTreeMap<&Vec<u8>, Vec<&Span>>,
        parent: &Vec<u8>,
        depth: usize,
    ) {
        let mut own = spans.get(parent).cloned().unwrap_or_default();
        own.sort_by_key(|span| span.start_time_unix_nano);
        for span in own {
            let attribute = |name: &str| {
                let found = span.attributes.iter().find(|found| found.key == name)?;
                match found.value.as_ref()?.value.as_ref()? {
                    any_value::Value::StringValue(text) => Some(text.clone()),
                    _ => None,
                }
            };
            let part = attribute("part").map(|part| match &*part {
                "Orig" => "original".into(),
                "Meta" => "metadata".into(),
                _ => "variant".to_owned(),
            });
            let part = part.map(|part| format!(": {part}")).unwrap_or_default();
            *tree += &format!("{}{}{part}\n", "  ".repeat(depth), span.name);
            add(tree, spans, &span.span_id, depth + 1);
        }
    }
    let mut tree = String::new();
    add(&mut tree, &children, &vec![], 0);
    println!("{tree}");
    let spec = spec();
    let expected = spec.split("```text spans\n").nth(1).unwrap();
    assert_eq!(tree, expected.split("```").next().unwrap());

    // The request that waits is linked to the task that makes the variant.
    let named = |name: &str| {
        let mut found = collected
            .spans()
            .into_iter()
            .filter(|span| span.name == name);
        (found.next().unwrap(), found.next()).0
    };
    let (wait, make) = (named("wait for variant"), named("make variant"));
    assert_eq!(wait.links.len(), 1);
    assert_eq!(wait.links[0].span_id, make.span_id);
}

/// The table in the spec has every metric, with its attributes.
#[test]
fn metrics() {
    let mut env = Env::with(&image_config());
    // They are events, which a filter can turn on.
    env.set("STDOUT_LOGS_FILTER", "off,moxyd=info,moxyd::metrics=trace");
    let server = env.serve();
    upload_and_read(&env, &server);
    let (code, output) = server.stop();
    assert_eq!(code, 0, "{output}");

    let kinds = ["monotonic_counter.", "counter.", "histogram."];
    let mut seen = BTreeSet::new();
    let mut sums = BTreeMap::<_, f64>::new();
    for line in output.lines() {
        let line: serde_json::Map<String, serde_json::Value> = serde_json::from_str(line).unwrap();
        let own = ["level", "rs_ctx", "timestamp"];
        let (metric, attributes): (Vec<_>, Vec<_>) = line
            .iter()
            .filter(|(name, _)| !own.contains(&name.as_str()))
            .partition(|(name, _)| kinds.iter().any(|kind| name.starts_with(kind)));
        let [(name, value)] = metric[..] else {
            continue;
        };
        *sums.entry(name.clone()).or_default() += value.as_f64().unwrap();
        let (kind, name) = name.split_once('.').unwrap();
        let attributes = attributes.into_iter().map(|(name, _)| format!("`{name}`"));
        let attributes: BTreeSet<_> = attributes.collect();
        seen.insert((name.to_owned(), kind.to_owned(), attributes));
    }
    // What has begun has also ended.
    for (name, sum) in sums {
        assert!(!name.starts_with("counter.") || sum == 0.0, "{name} {sum}");
    }

    let spec = spec();
    let rows = spec.lines().filter_map(|line| {
        let cells: Vec<_> = line.strip_prefix("| `moxyd.")?.split(" | ").collect();
        let attributes = cells[2].split(", ").map(str::to_owned);
        Some((
            format!("moxyd.{}", cells[0].trim_end_matches('`')),
            cells[1].to_owned(),
            attributes
                .filter(|name| name.starts_with('`'))
                .collect::<BTreeSet<_>>(),
        ))
    });
    let rows: Vec<_> = rows.collect();
    assert!(rows.len() > 10);
    for (name, kind, attributes) in &rows {
        let found: Vec<_> = seen.iter().filter(|(seen, ..)| seen == name).collect();
        // Only with a storage that fails.
        assert_eq!(found.is_empty(), name == "moxyd.storage.retries", "{name}");
        for (_, seen, own) in found {
            assert_eq!(seen, kind, "{name}");
            // `error.type` only if there is one.
            assert!(own.is_subset(attributes), "{name} {own:?}");
        }
    }
    for (name, ..) in &seen {
        assert!(
            rows.iter().any(|(row, ..)| row == name),
            "{name} is not in the spec"
        );
    }
}
