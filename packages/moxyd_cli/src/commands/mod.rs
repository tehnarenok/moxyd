mod check;
mod export;
mod key;
mod ping;
mod serve;
mod token;

use std::io::{Write, stdout};

use crate::{
    args::{Command, ConfigCommand, KeyCommand},
    error::{Error, Result},
    telemetry,
};

pub async fn run(command: Command) -> Result<()> {
    if !matches!(command, Command::Serve { .. }) {
        telemetry::log_to_stderr();
    }
    match command {
        Command::Serve { config } => serve::serve(&config).await,
        Command::Ping { config } => ping::ping(&config).await,
        Command::Config(ConfigCommand::Check { connect, config }) => {
            check::check(&config, connect).await
        }
        Command::Key(KeyCommand::Generate) => key::generate(),
        Command::Token(command) => token::token(command),
        Command::Export {
            bucket,
            dir,
            tenant,
            config,
        } => export::export(&config, bucket, &dir, tenant.as_ref()).await,
    }
}

/// The result of a command. Everything else goes to stderr.
fn print(text: &str) -> Result<()> {
    let mut out = stdout().lock();
    writeln!(out, "{text}")
        .and_then(|()| out.flush())
        .map_err(|err| Error::failed("cannot write the result", &err))
}
