//! Which sites may use a response in a script. Every bucket has its own rules,
//! so this is written by hand.

use std::collections::HashMap;

use axum::http::{
    HeaderMap, HeaderValue, Method,
    header::{
        ACCESS_CONTROL_ALLOW_CREDENTIALS, ACCESS_CONTROL_ALLOW_HEADERS,
        ACCESS_CONTROL_ALLOW_METHODS, ACCESS_CONTROL_ALLOW_ORIGIN, ACCESS_CONTROL_EXPOSE_HEADERS,
        ACCESS_CONTROL_MAX_AGE, ACCESS_CONTROL_REQUEST_METHOD, ORIGIN, VARY,
    },
};

use crate::{
    config::{Cors, ProxyConfig},
    error::{Error, Result},
    request::inside_moxyd,
};

const METHODS: &str = "GET, HEAD, POST";
const REQUEST_HEADERS: &str = "Content-Type, Range, If-None-Match";
const EXPOSED_HEADERS: &str = "ETag, Content-Range, Retry-After";
/// One hour, in seconds.
const PREFLIGHT_MAX_AGE: &str = "3600";

/// [`Cors`] of all buckets, ready for headers.
pub struct CorsRules {
    buckets: HashMap<String, Rule>,
    others: Rule,
}

enum Rule {
    None,
    Origins(Vec<HeaderValue>),
    Any,
}

/// What a request says about CORS. Taken before the request is handled.
pub struct CorsRequest<'a> {
    rule: &'a Rule,
    origin: Option<HeaderValue>,
    is_preflight: bool,
}

impl CorsRules {
    pub fn new(config: &ProxyConfig) -> Result<Self> {
        let buckets = config.buckets.iter();
        Ok(Self {
            buckets: buckets
                .map(|(name, bucket)| Ok((name.clone(), Rule::new(&bucket.cors)?)))
                .collect::<Result<_>>()?,
            others: Rule::new(&config.cors)?,
        })
    }

    pub fn request(&self, path: &str, method: &Method, headers: &HeaderMap) -> CorsRequest<'_> {
        let bucket = inside_moxyd(path)
            .and_then(|path| path.strip_prefix('/'))
            .and_then(|path| path.split('/').next());
        let mut origins = headers.get_all(ORIGIN).iter();
        CorsRequest {
            rule: bucket
                .and_then(|bucket| self.buckets.get(bucket))
                .unwrap_or(&self.others),
            origin: match (origins.next(), origins.next()) {
                (Some(origin), None) => Some(origin.clone()),
                _ => None,
            },
            is_preflight: is_preflight(method, headers),
        }
    }
}

impl Rule {
    fn new(cors: &Cors) -> Result<Self> {
        Ok(match cors {
            Cors::None => Self::None,
            Cors::Any => Self::Any,
            Cors::Origins(origins) => Self::Origins(
                origins
                    .iter()
                    .map(|origin| {
                        HeaderValue::from_str(origin)
                            .map_err(|_| Error::InvalidConfig(format!("invalid origin {origin:?}")))
                    })
                    .collect::<Result<_>>()?,
            ),
        })
    }
}

impl CorsRequest<'_> {
    pub fn add_headers(self, headers: &mut HeaderMap) {
        match self.rule {
            Rule::None => return,
            Rule::Any => {
                headers.insert(ACCESS_CONTROL_ALLOW_ORIGIN, HeaderValue::from_static("*"));
            }
            Rule::Origins(allowed) => {
                // Also without an origin, otherwise a cache would give this
                // response to a site that needs the headers.
                headers.append(VARY, HeaderValue::from_static("Origin"));
                let Some(origin) = self.origin.filter(|origin| allowed.contains(origin)) else {
                    return;
                };
                headers.insert(ACCESS_CONTROL_ALLOW_ORIGIN, origin);
                headers.insert(
                    ACCESS_CONTROL_ALLOW_CREDENTIALS,
                    HeaderValue::from_static("true"),
                );
            }
        }

        let others: &[_] = match self.is_preflight {
            true => &[
                (ACCESS_CONTROL_ALLOW_METHODS, METHODS),
                (ACCESS_CONTROL_ALLOW_HEADERS, REQUEST_HEADERS),
                (ACCESS_CONTROL_MAX_AGE, PREFLIGHT_MAX_AGE),
            ],
            false => &[(ACCESS_CONTROL_EXPOSE_HEADERS, EXPOSED_HEADERS)],
        };
        for (name, value) in others {
            headers.insert(name, HeaderValue::from_static(value));
        }
    }
}

/// Whether a browser asks for permission.
pub fn is_preflight(method: &Method, headers: &HeaderMap) -> bool {
    method == Method::OPTIONS && headers.contains_key(ACCESS_CONTROL_REQUEST_METHOD)
}
