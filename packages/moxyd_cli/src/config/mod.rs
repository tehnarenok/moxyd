//! Finding and reading the config file.

use std::{
    fs,
    io::{self, Read, stdin},
    path::Path,
};

use moxyd_config::{Config, Placeholders};

use crate::{
    args::ConfigArgs,
    error::{Error, Result},
};

const STDIN: &str = "-";

pub fn read(args: &ConfigArgs) -> Result<Config> {
    let text = text(&args.config, fs::read_to_string(&args.config))?;
    Config::parse(&text, var).map_err(|err| not_valid(&args.config, &err))
}

/// With `no_env`, variables that are not set have placeholders.
pub fn read_without_running(path: &Path, no_env: bool) -> Result<(Config, Placeholders)> {
    let text = text(path, fs::read_to_string(path))?;
    parse(path, &text, no_env)
}

/// Like [`read_without_running`], but `-` is stdin.
pub fn read_or_stdin(path: &Path, no_env: bool) -> Result<Config> {
    if !is_stdin(path) {
        return Ok(read_without_running(path, no_env)?.0);
    }
    let mut data = String::new();
    let result = stdin().read_to_string(&mut data).map(|_| data);
    let text = text(path, result)?;
    Ok(parse(path, &text, no_env)?.0)
}

pub fn is_stdin(path: &Path) -> bool {
    path.as_os_str() == STDIN
}

fn parse(path: &Path, text: &str, no_env: bool) -> Result<(Config, Placeholders)> {
    match no_env {
        true => Config::parse_with_placeholders(text, var),
        false => Config::parse(text, var).map(|config| (config, Placeholders::default())),
    }
    .map_err(|err| not_valid(path, &err))
}

fn var(name: &str) -> Option<String> {
    std::env::var(name).ok()
}

fn text(path: &Path, result: io::Result<String>) -> Result<String> {
    result.map_err(|err| {
        let path = path.display();
        Error::invalid(format!("cannot read the config `{path}`: {err}"))
    })
}

fn not_valid(path: &Path, err: &moxyd_config::Error) -> Error {
    // One problem per line.
    let path = path.display();
    Error::invalid(format!("the config `{path}` is not valid\n{err}"))
}
