use std::collections::HashMap;

use moxyd_image::{Output, SourceFormat};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Images {
    /// In bytes.
    pub max_size: u64,
    pub max_pixels: u64,
    pub variants: HashMap<String, Variant>,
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
