//! `moxyd`, the only binary. Connects the other crates with the outside:
//! arguments, environment, files, signals, output and telemetry. See `SPEC.md`.

mod args;
mod commands;
mod config;
mod error;
mod requests;
mod signals;
mod telemetry;

use std::{
    env,
    io::{Write, stderr},
    process::ExitCode,
};

use clap::Parser;
use tokio::runtime::Runtime;

use crate::{
    args::Args,
    error::{Error, Result},
};

fn main() -> ExitCode {
    // Before anything else reads the environment or starts a thread.
    remove_empty_variables();
    // Ends the process itself with code 2 if they are wrong.
    let args = Args::parse();

    match run(args) {
        Ok(code) => code,
        Err(err) => {
            // Nothing is left to do if this fails too.
            let _ = writeln!(stderr(), "error: {err}");
            err.exit_code()
        }
    }
}

/// `${VAR:-}` in a file for Docker Compose sets a variable to nothing. The
/// libraries take that as a value: an endpoint without an address, or a filter
/// that hides everything.
fn remove_empty_variables() {
    let empty: Vec<_> = env::vars_os()
        .filter(|(name, value)| value.is_empty() && is_telemetry(&name.to_string_lossy()))
        .collect();
    for (name, _) in empty {
        // SAFETY: called at the start of `main`, so there is only one thread.
        unsafe { env::remove_var(name) };
    }
}

fn is_telemetry(name: &str) -> bool {
    name.starts_with("OTEL_") || ["RUST_LOG", "STDOUT_LOGS_FILTER"].contains(&name)
}

fn run(args: Args) -> Result<ExitCode> {
    let runtime = Runtime::new().map_err(|err| Error::failed("cannot start", &err))?;
    let result = runtime.block_on(commands::run(args.command));
    // Otherwise a call that hangs, for example on a network disk, would keep the
    // process alive.
    runtime.shutdown_background();
    result
}
