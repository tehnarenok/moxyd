//! What names an object, and the rules for these names.
//!
//! Only what at least two crates need, and no logic beyond validation. Other
//! crates re-export these types, so their callers do not need this one.

pub mod metrics;
mod names;
mod object;
#[cfg(feature = "pattern")]
mod parameter;
#[cfg(feature = "serde")]
pub mod units;

pub use names::{Tile, UrlVariant, is_name, is_url_variant, is_value, is_variant_file};
pub use object::{InvalidField, MediaType, ObjectId, Tenant};
#[cfg(feature = "pattern")]
pub use parameter::{InvalidPattern, Parameter};

/// The original, in storage paths and in URLs. Not a valid variant.
pub const ORIG_NAME: &str = "_orig";
