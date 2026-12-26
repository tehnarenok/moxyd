//! Every change of pixels is a [`Transform`].

mod flatten;
mod orient;
mod pad;
mod resize;
mod srgb;

use std::borrow::Cow;

use sha2::{Digest, Sha256};

pub use self::{flatten::Flatten, orient::Orient, pad::Pad, resize::Resize, srgb::ToSrgb};
use crate::{
    error::Result,
    image::{Image, Shape},
};

pub trait Transform: Send + Sync {
    /// Shape of the result. A transform that keeps it does not create a new
    /// image, except when the pixels have to be edited and are borrowed.
    fn output(&self, input: Shape) -> Shape {
        input
    }

    /// Returns the image as is if there is nothing to do.
    fn apply<'a>(&self, image: Cow<'a, Image>) -> Result<Cow<'a, Image>>;

    /// Adds the settings that affect the result, after a tag of its own.
    fn fingerprint(&self, out: &mut Fingerprint);
}

/// Collects settings. All values have a fixed length or a length prefix, so
/// different settings never look the same.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Fingerprint(Vec<u8>);

impl Fingerprint {
    pub fn tag(&mut self, tag: &str) {
        self.0.push(tag.len() as u8);
        self.0.extend(tag.as_bytes());
    }

    pub fn bytes(&mut self, bytes: &[u8]) {
        self.0.extend(bytes);
    }

    pub fn number(&mut self, number: u32) {
        self.0.extend(number.to_be_bytes());
    }

    /// The first 8 hex digits of SHA-256.
    pub fn finish(&self) -> String {
        Sha256::digest(&self.0)[..4]
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect()
    }
}
