//! moxyd over HTTP: a request becomes a call of [`Core`], and the result a
//! response. Nothing about access or content is decided here. See `SPEC.md`.

mod config;
mod cors;
mod error;
mod request;
mod response;
mod routes;
mod server;

use std::{fmt, future::Future, sync::Arc};

use axum::{Router, middleware};
use moxyd_auth::Urls;
use moxyd_core::Core;
use tokio::net::TcpListener;

pub use config::{BucketHttp, Caching, Cdn, Cors, ProxyConfig};
pub use error::{Error, ErrorCode, Result};
pub use moxyd_auth::PublicUrl;
pub use routes::PING;

use cors::CorsRules;

/// Cheap to clone.
#[derive(Clone)]
pub struct Proxy {
    shared: Arc<Shared>,
}

/// What every request needs.
struct Shared {
    core: Core,
    config: ProxyConfig,
    urls: Urls,
    cors: CorsRules,
}

impl Proxy {
    pub fn new(core: Core, config: ProxyConfig) -> Result<Self> {
        let public_urls: Vec<_> = config
            .buckets
            .iter()
            .map(|(name, bucket)| (name.as_str(), &bucket.public_url))
            .collect();
        let urls = Urls::new(&public_urls).map_err(|err| {
            Error::InvalidConfig(match err {
                moxyd_auth::Error::InvalidConfig(reason) => reason,
                err => err.to_string(),
            })
        })?;

        Ok(Self {
            shared: Arc::new(Shared {
                core,
                urls,
                cors: CorsRules::new(&config)?,
                config,
            }),
        })
    }

    /// All routes. The caller can add layers.
    pub fn router(&self) -> Router {
        // One handler for everything, because `moxyd_auth` parses the paths.
        Router::new()
            .fallback(routes::handle)
            .layer(middleware::from_fn_with_state(
                self.shared.clone(),
                response::add_common_headers,
            ))
            .with_state(self.shared.clone())
    }

    /// Serves until `stop` is ready. Then finishes what is running, within
    /// `ProxyConfig::shutdown_timeout`, and shuts down [`Core`] too.
    ///
    /// `router` is the one of [`Proxy::router`], with the layers of the caller.
    pub async fn serve(
        self,
        router: Router,
        listener: TcpListener,
        stop: impl Future<Output = ()>,
    ) -> Result<()> {
        server::serve(&self.shared, router, listener, stop).await;
        Ok(())
    }
}

impl fmt::Debug for Proxy {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Proxy")
            .field("config", &self.shared.config)
            .finish_non_exhaustive()
    }
}

/// The code in the README.
#[cfg(doctest)]
#[doc = include_str!("../README.md")]
struct Readme;

#[cfg(test)]
mod tests;
