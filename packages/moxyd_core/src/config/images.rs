use std::collections::HashMap;

use moxyd_image::{Output, SourceFormat};
use moxyd_types::UrlVariant;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Images {
    /// In bytes.
    pub max_size: SourceLimit,
    pub max_pixels: SourceLimit,
    pub variants: HashMap<String, Variant>,
}

impl Images {
    /// Whether `small`, `small.webp` or `zoom@0_0_0.webp` exists, at least for
    /// some source format.
    pub fn has_variant(&self, name: &str) -> bool {
        let Some(UrlVariant { name, tile, format }) = UrlVariant::parse(name) else {
            return false;
        };
        self.variants.get(name).is_some_and(|variant| {
            let mut outputs = variant.outputs.values().flatten();
            outputs.any(|output| match (output.tiles, tile, format) {
                (Some(_), None, format) => format == Some(TILES_INFO),
                (None, Some(_), _) => false,
                (_, _, format) => format.is_none_or(|format| output.format.name() == format),
            })
        })
    }
}

/// `zoom.json` describes the tiles of `zoom`.
pub const TILES_INFO: &str = "json";

/// One limit for every source format.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SourceLimit([u64; SourceFormat::ALL.len()]);

impl SourceLimit {
    pub fn new(limit: impl Fn(SourceFormat) -> u64) -> Self {
        Self(SourceFormat::ALL.map(limit))
    }

    pub fn get(&self, format: SourceFormat) -> u64 {
        let mut limits = self.iter();
        let limit = limits.find(|(other, _)| *other == format);
        limit.map_or(0, |(_, limit)| limit)
    }

    pub fn iter(&self) -> impl Iterator<Item = (SourceFormat, u64)> {
        SourceFormat::ALL.into_iter().zip(self.0)
    }

    pub fn largest(&self) -> u64 {
        self.0.into_iter().max().unwrap_or(0)
    }
}

/// The same for all formats.
impl From<u64> for SourceLimit {
    fn from(limit: u64) -> Self {
        Self::new(|_| limit)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Variant {
    pub mode: Mode,
    /// For every source format, in order of preference. Never empty.
    pub outputs: HashMap<SourceFormat, Vec<Output>>,
}

/// What is generated at upload.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    /// Every format.
    Sync,
    /// The first format of the list.
    DefaultSync,
    /// Nothing.
    Lazy,
}
