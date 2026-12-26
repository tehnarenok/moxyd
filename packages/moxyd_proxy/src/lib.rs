//! moxyd over HTTP. So far only its config.

mod config;

pub use config::{BucketHttp, Caching, Cdn, Cors, DENIED_PREFIXES, ProxyConfig};
