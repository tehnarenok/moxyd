//! JSON inside of a token. Reading is strict: whatever is not exactly as
//! specified gives no access, also if a valid signature covers it.

use std::{fmt, marker::PhantomData};

use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use serde::{
    Deserialize, Deserializer, Serialize,
    de::{MapAccess, Visitor, value::MapAccessDeserializer},
};

use crate::access::{
    Deletion, Grant, Param, Scope, Upload, media_name, parse_media, validate_area,
    validate_exact_area,
};

/// Stands for "any". Not a valid name or value.
const ANY: &str = "*";

/// What a token allows. Its contents are valid.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Payload {
    Read(Vec<Grant>),
    /// With `None` it can be used until it expires.
    Write(Upload, Option<Once>),
    Delete(Deletion),
}

/// Makes a write token unique, so that it can be recognized when it comes again.
/// Without it, two tokens of the same second would be identical.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Once([u8; 16]);

impl Once {
    pub fn generate() -> crate::Result<Self> {
        let mut bytes = [0; 16];
        getrandom::fill(&mut bytes).map_err(|_| crate::Error::Random)?;
        Ok(Self(bytes))
    }

    fn parse(text: &str) -> Option<Self> {
        let bytes = URL_SAFE_NO_PAD.decode(text).ok()?;
        bytes.try_into().ok().map(Self)
    }
}

/// Bucket, tenant and value, in the order of the URL.
type Area = Vec<String>;

/// An enum, so exactly one of them.
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Json {
    Read(Vec<Area>),
    Write(Object<Write>),
    Delete(Area),
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Write {
    to: Area,
    /// Text, because an enum could also be written as an object.
    r#type: String,
    #[serde(default, deserialize_with = "not_null")]
    #[serde(skip_serializing_if = "Option::is_none")]
    max_size: Option<u64>,
    /// 16 random bytes in base64url.
    #[serde(default, deserialize_with = "not_null")]
    #[serde(skip_serializing_if = "Option::is_none")]
    once: Option<String>,
}

/// `null` is not the same as an absent field, it is a mistake.
fn not_null<'de, T: Deserialize<'de>, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<T>, D::Error> {
    T::deserialize(deserializer).map(Some)
}

/// Accepts only a JSON object. Derived code alone would also take the fields as
/// an array, without their names.
#[derive(Serialize)]
#[serde(transparent)]
struct Object<T>(T);

impl<'de, T: Deserialize<'de>> Deserialize<'de> for Object<T> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct ObjectVisitor<T>(PhantomData<T>);

        impl<'de, T: Deserialize<'de>> Visitor<'de> for ObjectVisitor<T> {
            type Value = T;

            fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
                f.write_str("an object")
            }

            fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<T, A::Error> {
                T::deserialize(MapAccessDeserializer::new(map))
            }
        }

        deserializer
            .deserialize_map(ObjectVisitor(PhantomData))
            .map(Self)
    }
}

impl Payload {
    pub fn to_json(&self) -> Vec<u8> {
        let json = match self {
            Self::Read(grants) => Json::Read(
                grants
                    .iter()
                    .map(|grant| to_area(&grant.bucket, &grant.scope))
                    .collect(),
            ),
            Self::Write(upload, once) => Json::Write(Object(Write {
                to: to_area(&upload.bucket, &upload.scope),
                r#type: media_name(upload.media).into(),
                max_size: upload.max_size,
                once: once.as_ref().map(|once| URL_SAFE_NO_PAD.encode(once.0)),
            })),
            Self::Delete(area) => Json::Delete(to_area(&area.bucket, &area.scope)),
        };
        serde_json::to_vec(&json).expect("only strings and numbers")
    }

    pub fn from_json(json: &[u8]) -> Option<Self> {
        Some(match serde_json::from_slice(json).ok()? {
            Json::Read(areas) if areas.is_empty() => return None,
            Json::Read(areas) => Self::Read(
                areas
                    .iter()
                    .map(|area| {
                        let (bucket, scope) = from_area(area)?;
                        validate_area(&bucket, &scope).ok()?;
                        Some(Grant { bucket, scope })
                    })
                    .collect::<Option<_>>()?,
            ),
            Json::Write(Object(write)) => {
                let (bucket, scope) = from_area(&write.to)?;
                validate_exact_area(&bucket, &scope).ok()?;
                if write.max_size == Some(0) {
                    return None;
                }
                let once = match write.once {
                    None => None,
                    Some(text) => Some(Once::parse(&text)?),
                };
                let upload = Upload {
                    bucket,
                    scope,
                    media: parse_media(&write.r#type)?,
                    max_size: write.max_size,
                };
                Self::Write(upload, once)
            }
            Json::Delete(area) => {
                let (bucket, scope) = from_area(&area)?;
                validate_exact_area(&bucket, &scope).ok()?;
                Self::Delete(Deletion { bucket, scope })
            }
        })
    }
}

fn to_area(bucket: &str, scope: &Scope) -> Area {
    let mut area = vec![bucket];
    match scope {
        Scope::NoTenant => {}
        Scope::Any => area.push(ANY),
        Scope::Tenant { name, param } => {
            area.push(name);
            match param {
                Param::None => {}
                Param::Exact(value) => area.push(value),
                Param::Any => area.push(ANY),
            }
        }
    }
    area.into_iter().map(Into::into).collect()
}

/// Names and values still have to be validated.
fn from_area(area: &[String]) -> Option<(String, Scope)> {
    let tenant = |name: &str, param| Scope::Tenant {
        name: name.into(),
        param,
    };
    let (bucket, scope) = match area {
        [bucket] => (bucket, Scope::NoTenant),
        [bucket, name] if name == ANY => (bucket, Scope::Any),
        [bucket, name] => (bucket, tenant(name, Param::None)),
        // `*` as a name next to a value is invalid, like any other bad name.
        [bucket, name, value] if value == ANY => (bucket, tenant(name, Param::Any)),
        [bucket, name, value] => (bucket, tenant(name, Param::Exact(value.clone()))),
        _ => return None,
    };
    Some((bucket.clone(), scope))
}

#[cfg(test)]
mod tests {
    use moxyd_types::MediaType;

    use super::*;

    fn parse(json: &str) -> Option<Payload> {
        Payload::from_json(json.as_bytes())
    }

    fn tenant(param: Param) -> Scope {
        Scope::Tenant {
            name: "users".into(),
            param,
        }
    }

    #[test]
    fn every_scope() {
        let check = |payload: Payload, json: String, valid: bool| {
            assert_eq!(String::from_utf8(payload.to_json()).unwrap(), json);
            assert_eq!(parse(&json), valid.then_some(payload), "{json}");
        };

        for (area, scope) in [
            (r#"["b"]"#, Scope::NoTenant),
            (r#"["b","*"]"#, Scope::Any),
            (r#"["b","users"]"#, tenant(Param::None)),
            (r#"["b","users","123"]"#, tenant(Param::Exact("123".into()))),
            (r#"["b","users","*"]"#, tenant(Param::Any)),
        ] {
            // `*` only for reading.
            let is_exact = !scope.has_any();
            let bucket = "b".to_owned();

            let read = Payload::Read(vec![Grant {
                bucket: bucket.clone(),
                scope: scope.clone(),
            }]);
            check(read, format!(r#"{{"read":[{area}]}}"#), true);

            let delete = Payload::Delete(Deletion {
                bucket: bucket.clone(),
                scope: scope.clone(),
            });
            check(delete, format!(r#"{{"delete":{area}}}"#), is_exact);

            for (media, name) in [(MediaType::Files, "files"), (MediaType::Images, "images")] {
                for (max_size, size) in [
                    (None, ""),
                    (Some(1), r#","max_size":1"#),
                    (Some(u64::MAX), r#","max_size":18446744073709551615"#),
                ] {
                    for (once, text) in [
                        (None, ""),
                        (Some(Once([0; 16])), r#","once":"AAAAAAAAAAAAAAAAAAAAAA""#),
                    ] {
                        let upload = Upload {
                            bucket: bucket.clone(),
                            scope: scope.clone(),
                            media,
                            max_size,
                        };
                        let fields = format!(r#""to":{area},"type":"{name}"{size}{text}"#);
                        let json = format!(r#"{{"write":{{{fields}}}}}"#);
                        check(Payload::Write(upload, once), json, is_exact);
                    }
                }
            }
        }
    }

    #[test]
    fn order_and_spaces_are_free() {
        let write = parse(r#"{"write":{"to":["b","users"],"type":"files","max_size":5}}"#);
        assert!(write.is_some());
        assert_eq!(
            parse(
                "{ \"write\": {\"max_size\": 5,\n\"type\": \"files\", \"to\": [ \"b\", \"users\" ]} } "
            ),
            write
        );
    }

    #[test]
    fn invalid_areas() {
        for area in [
            // Wrong number of parts.
            "[]",
            r#"["b","users","1","2"]"#,
            r#"["b","users","1",null]"#,
            // Not text.
            r#"[null]"#,
            r#"["b",null]"#,
            r#"["b",null,null]"#,
            r#"["b","users",null]"#,
            r#"["b","users",1]"#,
            r#"[1]"#,
            r#"[["b"]]"#,
            // `*` in the wrong place.
            r#"["*"]"#,
            r#"["*","users"]"#,
            r#"["b","*","1"]"#,
            r#"["b","*","*"]"#,
            // Invalid names.
            r#"[""]"#,
            r#"["B"]"#,
            r#"["b",""]"#,
            r#"["b","_default"]"#,
            r#"["b","users/1"]"#,
            r#"["b","users",""]"#,
            r#"["b","users",".."]"#,
            r#"["b","users","1/2"]"#,
            // Other types.
            "{}",
            r#"{"bucket":"b"}"#,
            r#"{"bucket":"b","tenant":"users","value":"1"}"#,
            r#"{"0":"b"}"#,
            r#""b""#,
            "null",
            "1",
        ] {
            for json in [
                format!(r#"{{"read":[{area}]}}"#),
                // One bad grant spoils the token.
                format!(r#"{{"read":[["b"],{area}]}}"#),
                format!(r#"{{"write":{{"to":{area},"type":"files"}}}}"#),
                format!(r#"{{"delete":{area}}}"#),
            ] {
                assert_eq!(parse(&json), None, "{json}");
            }
        }
    }

    #[test]
    fn invalid_uploads() {
        for fields in [
            r#""type":"files""#,
            r#""to":["b"]"#,
            r#""to":["b"],"type":null"#,
            r#""to":["b"],"type":"videos""#,
            r#""to":["b"],"type":"Files""#,
            r#""to":["b"],"type":"""#,
            r#""to":["b"],"type":1"#,
            r#""to":["b"],"type":["files"]"#,
            r#""to":["b"],"type":{"files":null}"#,
            r#""to":["b"],"type":"files","type":"files""#,
            r#""to":["b"],"to":["b"],"type":"files""#,
            r#""to":["b"],"type":"files","max_size":0"#,
            r#""to":["b"],"type":"files","max_size":-1"#,
            r#""to":["b"],"type":"files","max_size":1.5"#,
            r#""to":["b"],"type":"files","max_size":"1""#,
            r#""to":["b"],"type":"files","max_size":null"#,
            r#""to":["b"],"type":"files","max_size":18446744073709551616"#,
            r#""to":["b"],"type":"files","max_size":1,"max_size":1"#,
            r#""to":["b"],"type":"files","min_size":1"#,
            // Not 16 bytes, with padding, not base64url, another end of the last
            // byte.
            r#""to":["b"],"type":"files","once":"""#,
            r#""to":["b"],"type":"files","once":"AAAAAAAAAAAAAAAAAAAA""#,
            r#""to":["b"],"type":"files","once":"AAAAAAAAAAAAAAAAAAAAAAAA""#,
            r#""to":["b"],"type":"files","once":"AAAAAAAAAAAAAAAAAAAAAA==""#,
            r#""to":["b"],"type":"files","once":"AAAAAAAAAAAAAAAAAAAA+A""#,
            r#""to":["b"],"type":"files","once":"AAAAAAAAAAAAAAAAAAAAAB""#,
            r#""to":["b"],"type":"files","once":null"#,
            r#""to":["b"],"type":"files","once":true"#,
            // The names of an area are not repeated.
            r#""bucket":"b","type":"files""#,
        ] {
            let json = format!(r#"{{"write":{{{fields}}}}}"#);
            assert_eq!(parse(&json), None, "{json}");
        }
        // The settings need their names.
        assert_eq!(parse(r#"{"write":[["b"],"files",1]}"#), None);
        assert_eq!(parse(r#"{"write":["b","users","1"]}"#), None);
    }

    #[test]
    fn exactly_one_action() {
        for json in [
            "",
            "{}",
            "[]",
            "null",
            r#""read""#,
            r#"{"read":[]}"#,
            r#"{"read":null}"#,
            r#"{"read":["b"]}"#,
            r#"{"delete":[["b"]]}"#,
            r#"{"delete":null}"#,
            r#"{"list":[["b"]]}"#,
            r#"{"Read":[["b"]]}"#,
            r#"{"read":[["b"]],"delete":["b"]}"#,
            r#"{"read":[["b"]],"read":[["b"]]}"#,
            r#"{"read":[["b"]],"other":1}"#,
            r#"{"read":[["b"]]}{}"#,
            r#"{"read":[["b"]]} x"#,
            r#"{"read":[["b"],]}"#,
            r#"{"read":[["b"]]"#,
        ] {
            assert_eq!(parse(json), None, "{json}");
        }
        assert_eq!(Payload::from_json(b"{\"read\":[[\"\xff\"]]}"), None);
    }
}
