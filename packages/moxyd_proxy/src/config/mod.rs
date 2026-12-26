//! How moxyd looks in HTTP. Filled in by `moxyd_config`, which also resolves
//! inheritance: no field here means "inherited".

use std::{collections::HashMap, net::SocketAddr, time::Duration};

/// First segments of paths outside of the prefix, such as the health check
/// `/ping`. The prefix cannot be one of them.
pub const DENIED_PREFIXES: [&str; 1] = ["ping"];

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProxyConfig {
    pub listen: SocketAddr,
    /// First segment of every path, without slashes. Not one of
    /// [`DENIED_PREFIXES`].
    pub prefix: String,
    /// Name of the cookie with a read token.
    pub cookie: String,
    /// Only for unknown buckets, every other has its own.
    pub cors: Cors,
    /// Longest time without progress while a response is sent.
    pub response_idle_timeout: Duration,
    /// For the whole graceful shutdown.
    pub shutdown_timeout: Duration,
    /// The same buckets and tenants as in `moxyd_core::CoreConfig`.
    pub buckets: HashMap<String, BucketHttp>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BucketHttp {
    /// How clients reach the bucket. Can be only a path.
    pub public_url: String,
    pub cors: Cors,
    /// Whether `_session` is enabled.
    pub session: bool,
    /// For objects without a tenant.
    pub no_tenant: Caching,
    pub tenants: HashMap<String, Caching>,
}

/// How responses may be stored outside of moxyd.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Caching {
    pub cdn: Cdn,
    /// For public objects and signed URLs. Can be 0.
    pub max_age: Duration,
}

/// What a CDN may do with private objects.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Cdn {
    None,
    /// Store them, but ask moxyd before every response.
    Revalidate,
}

/// Which sites may call moxyd from a script.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Cors {
    None,
    /// Exact origins. Never empty.
    Origins(Vec<String>),
    /// `*`, without credentials.
    Any,
}
