//! Turns the text of the config file into the configs of the other crates:
//! checked, with defaults, and with every inherited value filled in.
//!
//! The only place with inheritance, and only `moxyd_cli` depends on it. No I/O:
//! the text and the variables are arguments. See `SPEC.md`.

mod changes;
mod check;
mod error;
mod placeholders;
mod raw;
mod resolve;
mod sdk;
mod text;

use moxyd_core::CoreConfig;
use moxyd_proxy::ProxyConfig;

pub use changes::{Change, Effect, Level};
pub use error::{Error, Problem};
pub use placeholders::Placeholders;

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
        Self::from_tree(tree, &expanded)
    }

    /// The same without the environment of the installation: variables that `var`
    /// does not have get a placeholder. For comparing configs and for `for_sdk`,
    /// never for running moxyd.
    pub fn parse_with_placeholders(
        text: &str,
        var: impl Fn(&str) -> Option<String>,
    ) -> Result<(Self, Placeholders), Error> {
        let placeholders = Placeholders::default();
        let (tree, expanded) = text::read(text, &|name| {
            let value = var(name).filter(|value| !value.is_empty());
            Some(value.unwrap_or_else(|| placeholders.add(name)))
        })?;
        match Self::from_tree(tree, &expanded) {
            Ok(config) => Ok((config, placeholders)),
            Err(err) => Err(placeholders.explain(err, &expanded)),
        }
    }

    fn from_tree(tree: yaml_serde::Value, expanded: &text::Expanded) -> Result<Self, Error> {
        let raw = raw::read(tree, expanded)?;
        check::check(&raw, expanded)?;
        Ok(resolve::resolve(raw))
    }
}

/// The code in the README.
#[cfg(doctest)]
#[doc = include_str!("../README.md")]
struct Readme;
