use std::{collections::BTreeMap, fmt};

use moxyd_image::{OutputFormat, SourceFormat, TransformConfig};
use serde::{
    Deserialize, Deserializer,
    de::{self, DeserializeSeed, IntoDeserializer, MapAccess, value::MapAccessDeserializer},
};

/// `mode`, `formats` and `tiles` next to the settings of `TransformConfig`.
pub struct Variant {
    pub mode: Mode,
    pub formats: BTreeMap<Source, Vec<OutputFormat>>,
    /// Side of a tile.
    pub tiles: Option<u32>,
    pub transform: TransformConfig,
}

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Mode {
    Sync,
    DefaultSync,
    Lazy,
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Source {
    Format(SourceFormat),
    /// `*`, every format that is not listed.
    Others,
}

impl<'de> Deserialize<'de> for Source {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        match String::deserialize(deserializer)?.as_str() {
            "*" => Ok(Self::Others),
            name => SourceFormat::deserialize(name.into_deserializer()).map(Self::Format),
        }
    }
}

impl Source {
    pub fn name(self) -> &'static str {
        match self {
            Self::Format(format) => format.name(),
            Self::Others => "*",
        }
    }
}

/// `#[serde(flatten)]` would accept unknown fields, so `widht: 128` would give
/// pictures of full size.
impl<'de> Deserialize<'de> for Variant {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Visitor;

        impl<'de> de::Visitor<'de> for Visitor {
            type Value = Variant;

            fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
                f.write_str("settings of a variant")
            }

            fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<Variant, A::Error> {
                let mut own = Own::default();
                let rest = Rest { map, own: &mut own };
                // Not `TransformConfig::deserialize`: that is the inherent function of
                // `remote = "Self"`, which does not validate.
                let transform: TransformConfig =
                    Deserialize::deserialize(MapAccessDeserializer::new(rest))?;

                if let Some(size) = own.tiles {
                    transform.validate_tiles(size).map_err(de::Error::custom)?;
                }

                Ok(Variant {
                    mode: own.mode.ok_or_else(|| de::Error::missing_field("mode"))?,
                    formats: own
                        .formats
                        .ok_or_else(|| de::Error::missing_field("formats"))?,
                    tiles: own.tiles,
                    transform,
                })
            }
        }

        deserializer.deserialize_map(Visitor)
    }
}

#[derive(Default)]
struct Own {
    mode: Option<Mode>,
    formats: Option<BTreeMap<Source, Vec<OutputFormat>>>,
    tiles: Option<u32>,
}

/// The map without the fields in `Own`, which are put there on the way.
struct Rest<'a, A> {
    map: A,
    own: &'a mut Own,
}

impl<'de, A: MapAccess<'de>> MapAccess<'de> for Rest<'_, A> {
    type Error = A::Error;

    fn next_key_seed<K: DeserializeSeed<'de>>(
        &mut self,
        seed: K,
    ) -> Result<Option<K::Value>, A::Error> {
        while let Some(key) = self.map.next_key::<String>()? {
            match key.as_str() {
                "mode" => self.own.mode = Some(self.map.next_value()?),
                "formats" => self.own.formats = Some(self.map.next_value()?),
                "tiles" => self.own.tiles = Some(self.map.next_value()?),
                _ => return seed.deserialize(key.into_deserializer()).map(Some),
            }
        }
        Ok(None)
    }

    fn next_value_seed<V: DeserializeSeed<'de>>(&mut self, seed: V) -> Result<V::Value, A::Error> {
        self.map.next_value_seed(seed)
    }
}
