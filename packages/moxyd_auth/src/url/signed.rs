use std::fmt;

use crate::error::{Error, Result};

const FOR_VARIANTS: &str = "variants";

/// Query parameters of a signed URL, still as text.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct SignedParams<'a> {
    /// `for=variants`
    pub all_variants: bool,
    pub key: &'a str,
    pub iat: &'a str,
    pub exp: &'a str,
    pub sig: &'a str,
}

impl fmt::Display for SignedParams<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.all_variants {
            write!(f, "for={FOR_VARIANTS}&")?;
        }
        let Self {
            key, iat, exp, sig, ..
        } = self;
        write!(f, "key={key}&iat={iat}&exp={exp}&sig={sig}")
    }
}

impl<'a> SignedParams<'a> {
    /// `None` if there is no `sig`. Other parameters are ignored.
    pub fn parse(query: &'a str) -> Option<Result<Self>> {
        let pairs = || {
            query
                .split('&')
                .map(|pair| pair.split_once('=').unwrap_or((pair, "")))
        };
        if !pairs().any(|(name, _)| name == "sig") {
            return None;
        }

        let find = |wanted| {
            let mut values = pairs().filter_map(|(name, value)| (name == wanted).then_some(value));
            match (values.next(), values.next()) {
                (_, Some(_)) => Err(Error::Malformed("a parameter is repeated")),
                (value, None) => Ok(value),
            }
        };
        let require = |name| find(name)?.ok_or(Error::Malformed("a parameter is missing"));

        Some((|| {
            Ok(Self {
                all_variants: match find("for")? {
                    None => false,
                    Some(FOR_VARIANTS) => true,
                    Some(_) => return Err(Error::Malformed("unknown value of `for`")),
                },
                key: require("key")?,
                iat: require("iat")?,
                exp: require("exp")?,
                sig: require("sig")?,
            })
        })())
    }
}
