//! Finding and reading the config file.

use std::fs;

use moxyd_config::Config;

use crate::{
    args::ConfigArgs,
    error::{Error, Result},
};

pub fn read(args: &ConfigArgs) -> Result<Config> {
    let path = args.config.display();
    let text = fs::read_to_string(&args.config)
        .map_err(|err| Error::invalid(format!("cannot read the config `{path}`: {err}")))?;
    // One problem per line.
    Config::parse(&text, |name| std::env::var(name).ok())
        .map_err(|err| Error::invalid(format!("the config `{path}` is not valid\n{err}")))
}
