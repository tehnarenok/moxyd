use std::{collections::HashSet, fmt, time::Duration};

use moxyd_types::DEFAULT_TENANT;
use serde::{Deserialize, Deserializer, de};

use super::{Issuer, IssuerKey, MaxLifetime, Rule, RuleTenant};

const UNITS: [(&str, u64); 4] = [("s", 1), ("m", 60), ("h", 3600), ("d", 86_400)];

/// `issuers` of the config: a map from names to settings.
#[derive(Clone, Debug, Default)]
pub struct Issuers(pub Vec<Issuer>);

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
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

pub fn duration<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Duration, D::Error> {
    let text = String::deserialize(deserializer)?;
    parse(&text).ok_or_else(|| {
        de::Error::invalid_value(de::Unexpected::Str(&text), &"a duration such as `24h`")
    })
}

fn parse(text: &str) -> Option<Duration> {
    UNITS.iter().find_map(|(unit, factor)| {
        let number = text.trim().strip_suffix(unit)?.trim_end();
        // `parse` alone would accept a leading plus.
        if !number.bytes().all(|byte| byte.is_ascii_digit()) {
            return None;
        }
        let secs = number.parse::<u64>().ok()?.checked_mul(*factor)?;
        Some(Duration::from_secs(secs))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn durations() {
        for (text, secs) in [("30s", 30), ("5m", 300), ("24h", 86_400), ("7 d", 604_800)] {
            assert_eq!(parse(text), Some(Duration::from_secs(secs)), "{text}");
        }
        for text in [
            "",
            "h",
            "24",
            "+1h",
            "-1h",
            "1.5h",
            "1w",
            "99999999999999999d",
        ] {
            assert_eq!(parse(text), None, "{text}");
        }
    }
}
