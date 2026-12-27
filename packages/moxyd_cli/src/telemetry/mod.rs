//! Where logs and traces go. The other crates only use `tracing`.

use std::{
    env,
    io::{self, IsTerminal},
    panic, thread,
    time::Duration,
};

use tokio::{sync::oneshot, time::timeout};
use tracing_subscriber::EnvFilter;
use tracing_utils::{InitBuilder, JsonFormatter};

use crate::error::{Error, Result};

/// For what is left at the end.
const TELEMETRY_TIMEOUT: Duration = Duration::from_secs(5);
const SERVICE_NAME: &str = "moxyd";
/// The default of `tracing-utils` is only errors.
const STDOUT_FILTER: &str = "warn,moxyd=info";
/// For all commands but `serve`.
const STDERR_FILTER: &str = "warn";

/// Logs as JSON on stdout, and the export over OTLP if it is configured.
pub struct Telemetry {
    /// Has no time limit of its own.
    finish: Box<dyn FnOnce() + Send>,
}

impl Telemetry {
    /// Needs the Tokio runtime.
    pub fn start() -> Result<Self> {
        let mut builder = InitBuilder::new()
            .with_otel_tracer_name(SERVICE_NAME.into())
            // The line of a request has its method and path already.
            .with_json_logs_formater(JsonFormatter::new().with_none_tracing());
        // Both would win over the variables.
        if !is_set("OTEL_SERVICE_NAME") {
            builder = builder.with_otel_service_name(SERVICE_NAME.into());
        }
        if !is_set("STDOUT_LOGS_FILTER") && !is_set("RUST_LOG") {
            builder = builder.with_logs_env_filter(EnvFilter::new(STDOUT_FILTER));
        }
        let finish = builder
            .init()
            .map_err(|err| Error::invalid(format!("cannot set up telemetry: {err}")))?;

        log_panics();
        Ok(Self {
            finish: Box::new(finish),
        })
    }

    /// Sends what is left, but does not wait for a collector that never answers.
    pub async fn finish(self) {
        let (done, finished) = oneshot::channel();
        // Not a task: it blocks, and the runtime is needed for sending.
        thread::spawn(move || {
            (self.finish)();
            let _ = done.send(());
        });
        if timeout(TELEMETRY_TIMEOUT, finished).await.is_err() {
            tracing::warn!("the collector is too slow, the last telemetry may be lost");
        }
    }
}

/// Text on stderr, because stdout is for the result.
pub fn log_to_stderr() {
    let filter = match is_set("RUST_LOG") {
        true => EnvFilter::from_default_env(),
        false => EnvFilter::new(STDERR_FILTER),
    };
    tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_writer(io::stderr)
        // Would otherwise also be in files and pipes.
        .with_ansi(io::stderr().is_terminal() && !is_set("NO_COLOR"))
        .init();
}

/// In the same format as everything else.
fn log_panics() {
    panic::set_hook(Box::new(|info| {
        let location = info.location().map(ToString::to_string);
        let message = info.payload_as_str().unwrap_or("unknown reason");
        tracing::error!(location, "panic: {message}");
    }));
}

fn is_set(name: &str) -> bool {
    env::var_os(name).is_some_and(|value| !value.is_empty())
}
