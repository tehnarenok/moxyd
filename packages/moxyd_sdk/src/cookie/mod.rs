//! `Set-Cookie` with a read token. See `SPEC.md`, section 4.

use std::time::{Duration, SystemTime};

use moxyd_auth::{Grant, Scope, UploadPath};
use moxyd_types::{MediaType, Tenant};

use crate::{
    Inner, ReadArea,
    area::check_lifetime,
    error::{Error, Result},
};

impl Inner {
    pub(crate) fn cookie(&self, areas: &[ReadArea], lifetime: Duration) -> Result<String> {
        for area in areas {
            area.check()?;
        }
        check_lifetime(lifetime, self.config.max_lifetime.read)?;
        let grants: Vec<Grant> = areas.iter().map(|area| area.grant.clone()).collect();
        let attributes = self.attributes(areas)?;
        let token = self
            .signer
            .read_token(&grants, lifetime, SystemTime::now())?;
        Ok(self.set_cookie(&token, lifetime.as_secs(), &attributes))
    }

    pub(crate) fn remove_cookie(&self, areas: &[ReadArea]) -> Result<String> {
        let attributes = self.attributes(areas)?;
        Ok(self.set_cookie("", 0, &attributes))
    }

    fn set_cookie(&self, value: &str, max_age: u64, attributes: &str) -> String {
        let name = &self.config.cookie;
        format!("{name}={value}; Max-Age={max_age}{attributes}")
    }

    /// Everything that depends only on the places, so that `remove_cookie` finds
    /// the same cookie.
    fn attributes(&self, areas: &[ReadArea]) -> Result<String> {
        let mut places = Vec::with_capacity(areas.len());
        for area in areas {
            places.push(self.locate(&area.grant)?);
        }
        let Some(first) = places.first() else {
            return Err(Error::InvalidArgument("a cookie needs at least one place"));
        };

        for place in &places {
            let host = &place.host;
            match &self.cookie_domain {
                Some(domain) if !is_within(host, domain) => {
                    return Err(Error::CookieDomain(format!(
                        "`{host}` is not `{domain}` or below it, so a browser would drop the cookie"
                    )));
                }
                None if *host != first.host => {
                    return Err(Error::CookieDomain(format!(
                        "`{}` and `{host}` cannot share a cookie without a `cookie_domain`",
                        first.host
                    )));
                }
                _ => {}
            }
        }

        let mut path = first.path.as_slice();
        for place in &places {
            let common = path.iter().zip(&place.path).take_while(|(a, b)| a == b);
            path = &path[..common.count()];
        }
        let domain = match &self.cookie_domain {
            Some(domain) => format!("; Domain={domain}"),
            None => String::new(),
        };
        let secure = match places.iter().all(|place| place.is_secure) {
            true => "; Secure",
            false => "",
        };
        Ok(format!(
            "; Path=/{}{domain}; HttpOnly{secure}; SameSite=Lax",
            path.join("/")
        ))
    }

    fn locate(&self, grant: &Grant) -> Result<Located> {
        let tenant = match &grant.scope {
            Scope::NoTenant | Scope::Any => None,
            Scope::Tenant { name, param } => Some(Tenant {
                name: name.clone(),
                value: match param {
                    moxyd_auth::Param::Exact(value) => Some(value.clone()),
                    _ => None,
                },
            }),
        };
        // The last segment is the type, which does not belong to a place.
        let url = self.urls.build_upload(&UploadPath {
            bucket: grant.bucket.clone(),
            tenant,
            media: MediaType::Files,
        })?;
        let (scheme, rest) = url.split_once("://").unwrap_or_default();
        let mut segments = rest.split('/').map(str::to_owned);
        let authority = segments.next().unwrap_or_default();
        let mut path: Vec<_> = segments.collect();
        path.pop();
        Ok(Located {
            is_secure: scheme == "https",
            host: host(&authority),
            path,
        })
    }
}

struct Located {
    is_secure: bool,
    /// Lowercase and without the port, which cookies do not know.
    host: String,
    /// Segments, up to the tenant or its value.
    path: Vec<String>,
}

fn host(authority: &str) -> String {
    // An IPv6 address has colons of its own.
    let end = match authority.rfind(':') {
        Some(colon) if !authority[colon..].contains(']') => colon,
        _ => authority.len(),
    };
    authority[..end].to_ascii_lowercase()
}

fn is_within(host: &str, domain: &str) -> bool {
    host.strip_suffix(domain)
        .is_some_and(|rest| rest.is_empty() || rest.ends_with('.'))
}

/// Returns it in lowercase.
pub fn check_domain(domain: String) -> Result<String> {
    let is_label = |label: &str| {
        !label.is_empty()
            && label
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-')
    };
    match domain.split('.').all(is_label) {
        true => Ok(domain.to_ascii_lowercase()),
        false => Err(Error::InvalidConfig(
            "`cookie_domain` must be a name such as `example.com`".into(),
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hosts() {
        for (authority, expected) in [
            ("Example.com", "example.com"),
            ("example.com:8080", "example.com"),
            ("[::1]:80", "[::1]"),
            ("[::1]", "[::1]"),
        ] {
            assert_eq!(host(authority), expected);
        }
        for (host, expected) in [
            ("example.com", true),
            ("a.b.example.com", true),
            ("badexample.com", false),
            ("example.com.evil.com", false),
            ("com", false),
        ] {
            assert_eq!(is_within(host, "example.com"), expected, "{host}");
        }
        for bad in ["", ".example.com", "example.com.", "a b", "a;b", "a/b"] {
            assert!(check_domain(bad.into()).is_err(), "{bad}");
        }
    }
}
