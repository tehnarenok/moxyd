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
    // Ends the process itself with code 2 if they are wrong.
    let args = Args::parse();

    match run(args) {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            // Nothing is left to do if this fails too.
            let _ = writeln!(stderr(), "error: {err}");
            err.exit_code()
        }
    }
}

fn run(args: Args) -> Result<()> {
    let runtime = Runtime::new().map_err(|err| Error::failed("cannot start", &err))?;
    let result = runtime.block_on(commands::run(args.command));
    // Otherwise a call that hangs, for example on a network disk, would keep the
    // process alive.
    runtime.shutdown_background();
    result
}
