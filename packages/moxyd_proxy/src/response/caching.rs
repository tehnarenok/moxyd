use std::time::{Duration, SystemTime};

use axum::http::{
    HeaderMap, HeaderValue,
    header::{CACHE_CONTROL, ETAG, VARY},
};
use moxyd_auth::{ObjectPath, UrlName};
use moxyd_core::{Found, GrantedBy};

use crate::config::{Caching, Cdn, ProxyConfig};

/// If the config of `Core` has a place that ours does not.
const UNKNOWN_PLACE: Caching = Caching {
    cdn: Cdn::None,
    max_age: Duration::ZERO,
};

/// The headers that 200, 206 and 304 have in common.
pub struct CacheHeaders {
    cache_control: String,
    varies_by_accept: bool,
}

impl CacheHeaders {
    pub fn new(config: &ProxyConfig, path: &ObjectPath, found: &Found) -> Self {
        let caching = caching(config, path);
        Self {
            cache_control: cache_control(
                caching,
                found.grant(),
                found.expires_at(),
                SystemTime::now(),
            ),
            varies_by_accept: matches!(&path.name, UrlName::Variant(name) if !name.contains('.')),
        }
    }

    pub fn add(self, headers: &mut HeaderMap, etag: &str) {
        if let Ok(value) = HeaderValue::try_from(self.cache_control) {
            headers.insert(CACHE_CONTROL, value);
        }
        if let Ok(value) = HeaderValue::try_from(format!("\"{etag}\"")) {
            headers.insert(ETAG, value);
        }
        if self.varies_by_accept {
            headers.append(VARY, HeaderValue::from_static("Accept"));
        }
    }
}

fn caching(config: &ProxyConfig, path: &ObjectPath) -> Caching {
    let object = &path.object;
    config
        .buckets
        .get(&object.bucket)
        .and_then(|bucket| match &object.tenant {
            Some(tenant) => bucket.tenants.get(&tenant.name).copied(),
            None => Some(bucket.no_tenant),
        })
        .unwrap_or(UNKNOWN_PLACE)
}

/// What needs a token must never be `public` without `no-cache`: a CDN would
/// give it to everyone.
fn cache_control(
    caching: Caching,
    grant: GrantedBy,
    expires_at: Option<SystemTime>,
    now: SystemTime,
) -> String {
    match (grant, caching.cdn) {
        (GrantedBy::Public | GrantedBy::SignedUrl, _) => {
            let left = expires_at.map(|end| end.duration_since(now).unwrap_or_default());
            let max_age = left.map_or(caching.max_age, |left| left.min(caching.max_age));
            format!("public, max-age={}", max_age.as_secs())
        }
        (GrantedBy::Token, Cdn::None) => "private, no-cache".into(),
        (GrantedBy::Token, Cdn::Revalidate) => "public, no-cache".into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_grant() {
        let now = SystemTime::now();
        let secs = Duration::from_secs;
        let ms = Duration::from_millis;
        for cdn in [Cdn::None, Cdn::Revalidate] {
            let caching = Caching {
                cdn,
                max_age: secs(100),
            };
            for grant in [GrantedBy::Public, GrantedBy::SignedUrl] {
                for (expires_at, expected) in [
                    (None, 100),
                    (Some(now + secs(1000)), 100),
                    (Some(now + secs(100)), 100),
                    (Some(now + ms(99_999)), 99),
                    (Some(now + ms(999)), 0),
                    (Some(now), 0),
                    (Some(now - secs(1)), 0),
                ] {
                    assert_eq!(
                        cache_control(caching, grant, expires_at, now),
                        format!("public, max-age={expected}"),
                    );
                }
            }
            for expires_at in [None, Some(now + secs(1000))] {
                assert_eq!(
                    cache_control(caching, GrantedBy::Token, expires_at, now),
                    match cdn {
                        Cdn::None => "private, no-cache",
                        Cdn::Revalidate => "public, no-cache",
                    },
                );
            }
        }
    }
}
