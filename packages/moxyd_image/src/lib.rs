//! Turns one image into one or more new images: resized, cropped, in another
//! format, without metadata.
//!
//! The entry point is [`ImageProcessor`]. It owns the queue and the limits, so
//! there must be only one per process. See `SPEC.md`.

mod config;
mod error;
mod formats;
mod image;
mod math;
mod processor;
mod tiles;
mod transform;

pub use config::{Aspect, Background, Fit, Limits, Position, Quality, TransformConfig};
pub use error::{BoxError, Error, Result};
pub use formats::{ImageInfo, OutputFormat, Probe, SourceFormat, detect, probe, probe_parts};
pub use processor::{
    ImageProcessor, Job, Output, Place, Processed, ProcessedImage, fingerprint, plan,
};
pub use tiles::{Tile, TileIndex, Tiles};

/// For benchmarks and tests, also of other crates. Not part of the API.
#[cfg(feature = "internals")]
#[doc(hidden)]
pub mod internals {
    pub mod tiff;

    pub use crate::{
        config::Target,
        formats::{Decoded, Decoder, Encoder, Header, Parallel, decoder, encoder},
        image::{Image, Orientation, Shape},
        processor::pipeline::{FIXED_MEMORY, Pipeline, estimate, estimate_decoded},
        transform::{Flatten, Orient, Pad, Resize, ToSrgb, Transform},
    };
}

#[cfg(panic = "abort")]
compile_error!("moxyd_image needs panic = \"unwind\": it catches panics of codecs");

/// The code in the README.
#[cfg(doctest)]
#[doc = include_str!("../README.md")]
struct Readme;
