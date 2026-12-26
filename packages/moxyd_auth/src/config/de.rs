use std::{collections::HashSet, fmt};

use moxyd_types::DEFAULT_TENANT;
use serde::{Deserialize, Deserializer, de};

use super::{Issuer, IssuerKey, MaxLifetime, Rule, RuleTenant};

/// `issuers` of the config: a map from names to settings.
#[derive(Clone, Debug, Default)]
pub struct Issuers(pub Vec<Issuer>);

#[derive(Deserialize)]
#[serde(deny_unknown_fields, expecting = "settings of an issuer")]
struct Settings {
    keys: Vec<IssuerKey>,
    #[serde(default)]
    max_lifetime: MaxLifetime,
    allow: Vec<Rule>,
}

impl<'de> Deserialize<'de> for Issuers {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Visitor;

        impl<'de> de::Visitor<'de> for Visitor {
            type Value = Issuers;

            fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
                f.write_str("a map of issuers")
            }

            fn visit_map<A: de::MapAccess<'de>>(self, mut map: A) -> Result<Issuers, A::Error> {
                let mut names = HashSet::new();
                let mut issuers = Vec::new();

                while let Some((name, settings)) = map.next_entry::<String, Settings>()? {
                    if !names.insert(name.clone()) {
                        return Err(de::Error::custom(format!("issuer {name:?} is repeated")));
                    }
                    issuers.push(Issuer {
                        name,
                        keys: settings.keys,
                        max_lifetime: settings.max_lifetime,
                        allow: settings.allow,
                    });
                }

                Ok(Issuers(issuers))
            }
        }

        deserializer.deserialize_map(Visitor)
    }
}

impl<'de> Deserialize<'de> for RuleTenant {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let name = String::deserialize(deserializer)?;
        Ok(match name.as_str() {
            DEFAULT_TENANT => Self::NoTenant,
            _ => Self::Named(name),
        })
    }
}
