//! For backends that use moxyd: upload URLs, cookies, URLs of objects with and
//! without a signature, and uploads from the backend itself.
//!
//! The entry point is [`Moxyd`]. A backend works with places in its own terms: a
//! bucket, a tenant and a value. URLs, tokens and cookies are opaque for it.
//!
//! ```no_run
//! use std::time::Duration;
//! use moxyd_sdk::{Config, MediaType, Moxyd, Secret, Settings};
//!
//! # fn main() -> Result<(), Box<dyn std::error::Error>> {
//! # let (json, secret, user_id) = ("", "", "");
//! let moxyd = Moxyd::new(Settings {
//!     config: Config::from_json(json)?, // `moxyd config sdk backend`
//!     secret: Secret::from_base64(secret)?,
//!     cookie_domain: Some("example.com".into()),
//!     endpoint: Some("http://moxyd:8080".into()),
//! })?;
//! let area = moxyd.bucket("my-bucket")?.tenant_value("users", user_id)?;
//! let url = area.upload_url(MediaType::Images, Some(10 << 20), Duration::from_secs(300))?;
//! # Ok(())
//! # }
//! ```
//!
//! See `SPEC.md`.

mod area;
pub mod config;
mod cookie;
mod error;
mod object;
#[cfg(feature = "client")]
mod request;
#[cfg(feature = "client")]
mod trace;
#[cfg(feature = "client")]
mod upload;

use std::{collections::HashMap, fmt, sync::Arc, time::Duration};

use moxyd_auth::{Signer, Urls};
use moxyd_types::Parameter;
#[cfg(feature = "client")]
use tracing::Instrument;

pub use area::{Area, Bucket, ReadArea};
pub use config::Config;
pub use error::{BoxError, Error, Refusal, Result};
pub use moxyd_auth::{Op, PublicUrl, Secret};
pub use moxyd_types::MediaType;
pub use object::{Object, Url};
#[cfg(feature = "client")]
pub use upload::{Tiles, Upload, Uploaded, UploadedImage, UploadedVariant};
pub use uuid::Uuid;

/// Cheap to clone.
#[derive(Clone)]
pub struct Moxyd {
    inner: Arc<Inner>,
}

#[derive(Clone, Debug)]
pub struct Settings {
    pub config: Config,
    /// Of `key_id` in the config. From `moxyd key generate`.
    pub secret: Secret,
    /// Common parent domain of the site and moxyd. `None`: both have the same
    /// host.
    pub cookie_domain: Option<String>,
    /// How the backend reaches moxyd, without `/moxyd`. Only for requests, all
    /// others get the `public_url`.
    pub endpoint: Option<String>,
}

struct Inner {
    config: Config,
    signer: Signer,
    urls: Urls,
    /// By bucket and tenant.
    parameters: HashMap<(String, String), Parameter>,
    /// Lowercase.
    cookie_domain: Option<String>,
    #[cfg(feature = "client")]
    client: Option<request::Client>,
}

impl Moxyd {
    /// Reads and calculates only, see `check_connection` for more.
    pub fn new(settings: Settings) -> Result<Self> {
        let Settings {
            config,
            secret,
            cookie_domain,
            endpoint,
        } = settings;
        config.check()?;

        let public_urls: Vec<_> = config
            .buckets
            .iter()
            .map(|(name, bucket)| (name.as_str(), &bucket.public_url))
            .collect();
        let urls = Urls::new(&public_urls)?;
        let mut parameters = HashMap::new();
        for (bucket, settings) in &config.buckets {
            for (tenant, settings) in &settings.tenants {
                let Some(parameter) = &settings.parameter else {
                    continue;
                };
                let parameter =
                    Parameter::new(&parameter.name, &parameter.pattern).map_err(|err| {
                        Error::InvalidConfig(format!("tenant `{tenant}` of `{bucket}`: {err}"))
                    })?;
                parameters.insert((bucket.clone(), tenant.clone()), parameter);
            }
        }

        // Also checked without the client, so that a mistake shows early.
        let endpoint = endpoint
            .map(|endpoint| check_endpoint(&config, endpoint))
            .transpose()?;
        #[cfg(not(feature = "client"))]
        drop(endpoint);
        Ok(Self {
            inner: Arc::new(Inner {
                signer: Signer::new(&config.key_id, secret)?,
                urls,
                parameters,
                cookie_domain: cookie_domain.map(cookie::check_domain).transpose()?,
                #[cfg(feature = "client")]
                client: endpoint.map(request::Client::new).transpose()?,
                config,
            }),
        })
    }

    pub fn bucket(&self, name: &str) -> Result<Bucket> {
        match self.inner.config.buckets.contains_key(name) {
            true => Ok(Bucket::new(self.inner.clone(), name)),
            false => Err(Error::UnknownPlace(format!("there is no bucket `{name}`"))),
        }
    }

    /// Value of `Set-Cookie` for reading everything in these places.
    ///
    /// **All places in one call:** a second cookie with the same path replaces
    /// the first one. It cannot be revoked, so use about an hour, and send a new
    /// one with ordinary responses.
    pub fn cookie<A: Into<ReadArea>>(
        &self,
        areas: impl IntoIterator<Item = A>,
        lifetime: Duration,
    ) -> Result<String> {
        let areas: Vec<_> = areas.into_iter().map(Into::into).collect();
        self.inner.cookie(&areas, lifetime)
    }

    /// Value of `Set-Cookie` that removes the cookie, for a logout. Needs the
    /// same places as [`cookie`](Self::cookie).
    pub fn remove_cookie<A: Into<ReadArea>>(
        &self,
        areas: impl IntoIterator<Item = A>,
    ) -> Result<String> {
        let areas: Vec<_> = areas.into_iter().map(Into::into).collect();
        self.inner.remove_cookie(&areas)
    }

    /// For the start of the backend: do the secret, the clock and the config fit
    /// to moxyd? Otherwise a mistake only shows as broken images.
    ///
    /// Needs a private place in the config, and one whose values the SDK can make
    /// up. Without it, this only tells whether moxyd answers.
    #[cfg(feature = "client")]
    pub async fn check_connection(&self) -> Result<()> {
        let call = trace::Call::start("check_connection", &reqwest::Method::HEAD, None);
        let result = self.inner.check_connection().instrument(call.span()).await;
        call.finish(result.as_ref().map(|()| "ok"));
        result
    }
}

/// How the backend reaches moxyd.
#[cfg_attr(not(feature = "client"), expect(dead_code))]
struct Endpoint {
    /// Without a slash at the end.
    base: String,
    /// Like the public ones.
    urls: Urls,
}

fn check_endpoint(config: &Config, endpoint: String) -> Result<Endpoint> {
    let fail = |reason: &str| Err(Error::InvalidConfig(format!("`endpoint` {reason}")));
    if endpoint.starts_with("https://") && !cfg!(feature = "tls") {
        return fail("has `https`, which needs the feature `tls` of `moxyd_sdk`");
    }
    let endpoint = PublicUrl {
        base: endpoint.strip_suffix('/').unwrap_or(&endpoint).into(),
        with_moxyd: true,
    };
    let buckets: Vec<_> = config
        .buckets
        .keys()
        .map(|name| (name.as_str(), &endpoint))
        .collect();
    // The names are already checked.
    match Urls::new(&buckets) {
        Ok(urls) => Ok(Endpoint {
            base: endpoint.base,
            urls,
        }),
        Err(_) => fail("must be a full URL such as `http://moxyd:8080`, without `/moxyd`"),
    }
}

/// Without the secret and everything that is calculated.
impl fmt::Debug for Moxyd {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Moxyd")
            .field("key_id", &self.inner.config.key_id)
            .finish_non_exhaustive()
    }
}

/// The code in the README.
#[cfg(all(doctest, feature = "client"))]
#[doc = include_str!("../README.md")]
struct Readme;
