//! Why a command failed, and its exit code.

use std::{fmt, process::ExitCode};

pub type Result<T, E = Error> = std::result::Result<T, E>;

#[derive(Debug)]
pub enum Error {
    /// Wrong arguments or an invalid config. Nothing was done.
    Invalid(String),
    /// Something went wrong while running.
    Failed(String),
}

impl Error {
    pub fn invalid(reason: impl Into<String>) -> Self {
        Self::Invalid(reason.into())
    }

    pub fn failed(what: &str, err: &dyn std::error::Error) -> Self {
        Self::Failed(format!("{what}: {}", chain(err)))
    }

    pub fn exit_code(&self) -> ExitCode {
        ExitCode::from(match self {
            Self::Failed(_) => 1,
            Self::Invalid(_) => 2,
        })
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Invalid(reason) | Self::Failed(reason) => f.write_str(reason),
        }
    }
}

impl From<moxyd_core::Error> for Error {
    fn from(err: moxyd_core::Error) -> Self {
        match err {
            moxyd_core::Error::InvalidConfig(_) => Self::Invalid(err.to_string()),
            err => Self::Failed(chain(&err)),
        }
    }
}

impl From<moxyd_proxy::Error> for Error {
    fn from(err: moxyd_proxy::Error) -> Self {
        Self::Invalid(err.to_string())
    }
}

impl From<moxyd_auth::Error> for Error {
    fn from(err: moxyd_auth::Error) -> Self {
        match err {
            moxyd_auth::Error::Random => Self::Failed(err.to_string()),
            err => Self::Invalid(err.to_string()),
        }
    }
}

/// With all sources: the first text alone is often only "the storage failed".
pub fn chain(err: &dyn std::error::Error) -> String {
    let mut text = err.to_string();
    let mut source = err.source();
    while let Some(err) = source {
        let reason = err.to_string();
        // Some errors already contain the text of their source.
        if !text.ends_with(&reason) {
            text = format!("{text}: {reason}");
        }
        source = err.source();
    }
    text
}
