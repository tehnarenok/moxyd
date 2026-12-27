mod check;
mod diff;
mod export;
mod key;
mod ping;
mod sdk;
mod serve;
mod token;

use std::{
    io::{Write, stdout},
    process::ExitCode,
};

use crate::{
    args::{Command, ConfigCommand, KeyCommand},
    error::{Error, Result},
    telemetry,
};

/// The exit code if nothing has failed.
pub async fn run(command: Command) -> Result<ExitCode> {
    if !matches!(command, Command::Serve { .. }) {
        telemetry::log_to_stderr();
    }
    match command {
        Command::Serve { config } => serve::serve(&config).await,
        Command::Ping { config } => ping::ping(&config).await,
        Command::Config(ConfigCommand::Check { connect, config }) => {
            check::check(&config, connect).await
        }
        Command::Config(ConfigCommand::Sdk {
            issuer,
            key,
            no_env,
            config,
        }) => sdk::sdk(&config, &issuer, key.as_deref(), no_env),
        Command::Config(ConfigCommand::Diff {
            old,
            new,
            fail_on,
            no_env,
        }) => return diff::diff(&old, &new, fail_on, no_env),
        Command::Key(KeyCommand::Generate) => key::generate(),
        Command::Token(command) => token::token(command),
        Command::Export {
            bucket,
            dir,
            tenant,
            config,
        } => export::export(&config, bucket, &dir, tenant.as_ref()).await,
    }?;
    Ok(ExitCode::SUCCESS)
}

/// The result of a command. Everything else goes to stderr.
fn print(text: &str) -> Result<()> {
    let mut out = stdout().lock();
    writeln!(out, "{text}")
        .and_then(|()| out.flush())
        .map_err(|err| Error::failed("cannot write the result", &err))
}
