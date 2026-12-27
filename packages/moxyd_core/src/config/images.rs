use std::collections::HashMap;

use moxyd_image::{Output, SourceFormat};

use crate::read::format_name;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Images {
    /// In bytes.
    pub max_size: u64,
    pub max_pixels: u64,
    pub variants: HashMap<String, Variant>,
}

impl Images {
    /// Whether `small` or `small.webp` exists, at least for some source format.
    pub fn has_variant(&self, name: &str) -> bool {
        let (name, format) = match name.split_once('.') {
            Some((name, format)) => (name, Some(format)),
            None => (name, None),
        };
        self.variants.get(name).is_some_and(|variant| {
            let mut outputs = variant.outputs.values().flatten();
            outputs.any(|output| format.is_none_or(|format| format_name(output.format) == format))
        })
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
