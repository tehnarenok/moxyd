//! Limits of images: one value, or one per source format.

use std::{collections::BTreeMap, fmt, marker::PhantomData};

use moxyd_image::SourceFormat;
use moxyd_types::units;
use serde::{
    Deserialize, Deserializer,
    de::{self, IntoDeserializer, MapAccess, value::MapAccessDeserializer},
};

use super::Source;

pub enum Limit {
    All(u64),
    Formats(BTreeMap<Source, u64>),
}

impl Limit {
    /// `None` if there is neither this format nor `*`.
    pub fn get(&self, format: SourceFormat) -> Option<u64> {
        match self {
            Self::All(limit) => Some(*limit),
            Self::Formats(limits) => limits
                .get(&Source::Format(format))
                .or_else(|| limits.get(&Source::Others))
                .copied(),
        }
    }
}

/// How one value is written.
trait Number: for<'de> Deserialize<'de> {
    const EXPECTED: &'static str;

    fn get(self) -> u64;
}

#[derive(Deserialize)]
#[serde(transparent)]
struct Size(#[serde(deserialize_with = "units::size")] u64);

impl Number for Size {
    const EXPECTED: &'static str = "a size such as `512MiB`, or one for each format";

    fn get(self) -> u64 {
        self.0
    }
}

impl Number for u64 {
    // Like for every other number, `explain` knows it.
    const EXPECTED: &'static str = "u64";

    fn get(self) -> u64 {
        self
    }
}

/// For `#[serde(deserialize_with)]`, with `#[serde(default)]`.
pub fn size<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<Limit>, D::Error> {
    limit::<Size, D>(deserializer).map(Some)
}

/// Like [`size`], without units.
pub fn count<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<Limit>, D::Error> {
    limit::<u64, D>(deserializer).map(Some)
}

fn limit<'de, N: Number, D: Deserializer<'de>>(deserializer: D) -> Result<Limit, D::Error> {
    struct Visitor<N>(PhantomData<N>);

    fn one<N: Number, E: de::Error>(value: impl IntoDeserializer<'static, E>) -> Result<Limit, E> {
        let number = N::deserialize(value.into_deserializer())?;
        Ok(Limit::All(number.get()))
    }

    impl<'de, N: Number> de::Visitor<'de> for Visitor<N> {
        type Value = Limit;

        fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
            f.write_str(N::EXPECTED)
        }

        fn visit_u64<E: de::Error>(self, value: u64) -> Result<Limit, E> {
            one::<N, E>(value)
        }

        fn visit_i64<E: de::Error>(self, value: i64) -> Result<Limit, E> {
            one::<N, E>(value)
        }

        fn visit_str<E: de::Error>(self, value: &str) -> Result<Limit, E> {
            one::<N, E>(value.to_owned())
        }

        fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<Limit, A::Error> {
            let limits = BTreeMap::<Source, N>::deserialize(MapAccessDeserializer::new(map))?;
            let limits = limits
                .into_iter()
                .map(|(source, limit)| (source, limit.get()));
            Ok(Limit::Formats(limits.collect()))
        }
    }

    deserializer.deserialize_any(Visitor::<N>(PhantomData))
}
