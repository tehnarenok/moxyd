//! Commands and options.

mod area;

use std::{path::PathBuf, time::Duration};

use clap::{Parser, Subcommand, ValueEnum};
use moxyd_auth::MediaType;
use moxyd_types::units::{parse_duration, parse_size};

pub use area::{Area, Within};

/// Media proxy in front of object storage
#[derive(Debug, Parser)]
#[command(name = "moxyd", version)]
pub struct Args {
    #[command(subcommand)]
    pub command: Command,
}

#[derive(Debug, Subcommand)]
pub enum Command {
    /// Run the server
    Serve {
        #[command(flatten)]
        config: ConfigArgs,
    },
    /// Check that the server with this config is running
    Ping {
        #[command(flatten)]
        config: ConfigArgs,
    },
    /// Work with the config file
    #[command(subcommand)]
    Config(ConfigCommand),
    /// Work with keys and secrets
    #[command(subcommand)]
    Key(KeyCommand),
    /// Make tokens and signed URLs by hand
    #[command(subcommand)]
    Token(TokenCommand),
    /// Decrypt all originals of a bucket into files
    Export {
        bucket: String,
        /// Created if it does not exist
        dir: PathBuf,
        /// Only this tenant, or only one value of it
        #[arg(long, value_name = "NAME[/VALUE]")]
        tenant: Option<Within>,
        #[command(flatten)]
        config: ConfigArgs,
    },
}

#[derive(Debug, clap::Args)]
pub struct ConfigArgs {
    /// Config file
    #[arg(
        short,
        long,
        value_name = "PATH",
        env = "MOXYD_CONFIG",
        default_value = "moxyd.yaml"
    )]
    pub config: PathBuf,
}

#[derive(Debug, Subcommand)]
pub enum ConfigCommand {
    /// Check the config and print what applies after inheritance
    Check {
        /// Also check that all storages can be reached
        #[arg(long)]
        connect: bool,
        #[command(flatten)]
        config: ConfigArgs,
    },
    /// Print the config of a backend, for `moxyd_sdk`. It has no secret
    Sdk {
        /// Name of the backend in `issuers`
        issuer: String,
        /// Id of the key of the backend. Needed if the issuer has more than one
        #[arg(long, value_name = "ID")]
        key: Option<String>,
        /// Variables do not have to be set
        #[arg(long)]
        no_env: bool,
        #[command(flatten)]
        config: ConfigArgs,
    },
    /// Print what a new config breaks for a running installation
    Diff {
        /// Config file that is in use, `-` for stdin
        old: PathBuf,
        /// Config file that will replace it, `-` for stdin
        new: PathBuf,
        /// Exit with 1 if there is such a change
        #[arg(long, value_name = "LEVEL", default_value = "error")]
        fail_on: FailOn,
        /// Variables do not have to be set
        #[arg(long)]
        no_env: bool,
    },
}

#[derive(Clone, Copy, Debug, ValueEnum)]
pub enum FailOn {
    /// Something stops working, or cannot be taken back
    Error,
    /// Any change that is printed
    Warn,
    Never,
}

#[derive(Debug, Subcommand)]
pub enum KeyCommand {
    /// Print a new random key, for `encryption` or `issuers`
    Generate,
}

/// What all commands of `token` have in common.
#[derive(Debug, clap::Args)]
pub struct SignArgs {
    /// Id of the key that signs. Needed if the config has more than one
    #[arg(long, value_name = "ID")]
    pub key: Option<String>,
    #[command(flatten)]
    pub config: ConfigArgs,
}

#[derive(Debug, Subcommand)]
pub enum TokenCommand {
    /// Print a token for reading, for the cookie
    Read {
        /// Such as `family`, `family/*`, `my-bucket/users/123`, `my-bucket/users/*`
        #[arg(required = true)]
        areas: Vec<Area>,
        #[arg(long, default_value = "1h", value_parser = lifetime)]
        lifetime: Duration,
        #[command(flatten)]
        sign: SignArgs,
    },
    /// Print a token for one upload
    Write {
        /// Such as `family` or `my-bucket/users/123`
        area: Area,
        media: Media,
        /// Can only lower the limit of the config
        #[arg(long, value_name = "SIZE", value_parser = size)]
        max_size: Option<u64>,
        #[arg(long, default_value = "5m", value_parser = lifetime)]
        lifetime: Duration,
        /// Print the complete URL for the upload
        #[arg(long)]
        url: bool,
        /// Can be used for any number of uploads until it expires
        #[arg(long)]
        many: bool,
        #[command(flatten)]
        sign: SignArgs,
    },
    /// Sign the URL of an object, or a template with `{variant}`
    Url {
        url: String,
        #[arg(long, default_value = "1d", value_parser = lifetime)]
        lifetime: Duration,
        #[command(flatten)]
        sign: SignArgs,
    },
}

#[derive(Clone, Copy, Debug, ValueEnum)]
pub enum Media {
    Files,
    Images,
}

impl From<Media> for MediaType {
    fn from(media: Media) -> Self {
        match media {
            Media::Files => Self::Files,
            Media::Images => Self::Images,
        }
    }
}

fn lifetime(text: &str) -> Result<Duration, &'static str> {
    parse_duration(text).ok_or("expected a duration such as `30s`, `5m`, `1h` or `1d`")
}

fn size(text: &str) -> Result<u64, &'static str> {
    parse_size(text).ok_or("expected a size such as `10MiB`, or a number of bytes")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn definition_is_valid() {
        use clap::CommandFactory;
        Args::command().debug_assert();
    }
}
