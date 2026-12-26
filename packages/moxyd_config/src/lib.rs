//! Turns the text of the config file into the configs of the other crates:
//! checked, with defaults, and with every inherited value filled in.
//!
//! The only place with inheritance, and only `moxyd_cli` depends on it. No I/O:
//! the text and the variables are arguments. See `SPEC.md`.

mod check;
mod error;
mod raw;
mod resolve;
mod text;

use moxyd_core::CoreConfig;
use moxyd_proxy::ProxyConfig;

pub use error::{Error, Problem};

/// The whole config. Both parts have the same buckets and tenants. Secrets are
/// hidden in `Debug`.
#[derive(Clone, Debug)]
pub struct Config {
    pub core: CoreConfig,
    pub proxy: ProxyConfig,
}

impl Config {
    /// `var` gives the value of a variable, usually from the environment.
    ///
    /// Does not repeat what the constructors of the other crates check, for
    /// example whether the id of a key is repeated.
    pub fn parse(text: &str, var: impl Fn(&str) -> Option<String>) -> Result<Self, Error> {
        let (tree, expanded) = text::read(text, &var)?;
        let raw = raw::read(tree, &expanded)?;
        check::check(&raw, &expanded)?;
        Ok(resolve::resolve(raw))
    }
}
