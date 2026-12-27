//! Areas, written like the path of a URL.

use std::str::FromStr;

use moxyd_auth::{Param, Scope};
use moxyd_config::Config;
use moxyd_types::is_value;

use crate::error::{Error, Result};

/// `<bucket>[/<tenant>[/<value>]]`, with `*` for everything in a bucket or in a
/// tenant.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Area {
    pub bucket: String,
    pub scope: Scope,
}

/// `<tenant>[/<value>]`. Without a value it is the whole tenant.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Within {
    pub tenant: String,
    pub value: Option<String>,
}

impl FromStr for Area {
    type Err = &'static str;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let parts: Vec<&str> = text.split('/').collect();
        if parts.contains(&"") {
            return Err("expected `<bucket>`, `<bucket>/<tenant>` or `<bucket>/<tenant>/<value>`");
        }
        let (bucket, scope) = match parts[..] {
            ["*", ..] | [_, "*", _] => return Err("`*` can only be the last part, after a bucket"),
            [bucket] => (bucket, Scope::NoTenant),
            [bucket, "*"] => (bucket, Scope::Any),
            [bucket, tenant] => (bucket, named(tenant, Param::None)),
            [bucket, tenant, "*"] => (bucket, named(tenant, Param::Any)),
            [bucket, tenant, value] => (bucket, named(tenant, Param::Exact(value.into()))),
            _ => return Err("expected at most a bucket, a tenant and a value"),
        };
        Ok(Self {
            bucket: bucket.into(),
            scope,
        })
    }
}

impl FromStr for Within {
    type Err = &'static str;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let (tenant, value) = match text.split_once('/') {
            Some((tenant, value)) => (tenant, Some(value)),
            None => (text, None),
        };
        if tenant.is_empty() || value == Some("") {
            return Err("expected `<tenant>` or `<tenant>/<value>`");
        }
        Ok(Self {
            tenant: tenant.into(),
            value: value.map(Into::into),
        })
    }
}

fn named(name: &str, param: Param) -> Scope {
    Scope::Tenant {
        name: name.into(),
        param,
    }
}

impl Area {
    pub fn within(bucket: String, within: &Within) -> Self {
        let param = within.value.clone().map_or(Param::Any, Param::Exact);
        Self {
            bucket,
            scope: named(&within.tenant, param),
        }
    }

    /// Whether there is such a place in the config. Otherwise a typo would only
    /// show later, as a 404 or as an empty export.
    pub fn check(&self, config: &Config) -> Result<()> {
        let Self { bucket, scope } = self;
        let Some(tenants) = config.core.buckets.get(bucket).map(|found| &found.tenants) else {
            return Err(Error::invalid(format!("there is no bucket `{bucket}`")));
        };
        let Scope::Tenant { name, param } = scope else {
            return Ok(());
        };
        let Some(tenant) = tenants.get(name) else {
            let reason = format!("there is no tenant `{name}` in the bucket `{bucket}`");
            return Err(Error::invalid(reason));
        };

        let reason = match (&tenant.parameter, param) {
            (_, Param::Any) | (None, Param::None) => return Ok(()),
            (Some(parameter), Param::Exact(value))
                if is_value(value) && parameter.matches(value) =>
            {
                return Ok(());
            }
            (Some(parameter), Param::Exact(value)) => {
                format!("`{value}` is not a valid `{}`", parameter.name())
            }
            (Some(parameter), Param::None) => {
                format!("needs a value: `{bucket}/{name}/<{}>`", parameter.name())
            }
            (None, Param::Exact(_)) => "has no values".into(),
        };
        Err(Error::invalid(format!("tenant `{name}`: {reason}")))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn areas() {
        for (text, scope) in [
            ("b", Scope::NoTenant),
            ("b/*", Scope::Any),
            ("b/users", named("users", Param::None)),
            ("b/users/*", named("users", Param::Any)),
            ("b/users/1", named("users", Param::Exact("1".into()))),
        ] {
            let bucket = "b".into();
            assert_eq!(text.parse(), Ok(Area { bucket, scope }), "{text}");
        }
        for text in ["", "*", "*/a", "/", "b/", "/b", "b//1", "b/*/1", "b/u/1/2"] {
            assert!(text.parse::<Area>().is_err(), "{text}");
        }
    }

    #[test]
    fn parts_of_a_bucket() {
        let within = |tenant: &str, value: Option<&str>| Within {
            tenant: tenant.into(),
            value: value.map(Into::into),
        };
        assert_eq!("users".parse(), Ok(within("users", None)));
        assert_eq!("users/1".parse(), Ok(within("users", Some("1"))));
        for text in ["", "/", "users/", "/1"] {
            assert!(text.parse::<Within>().is_err(), "{text}");
        }
    }
}
