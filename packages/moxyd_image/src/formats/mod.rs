//! Every codec is behind a trait. The codec crates are used only inside the
//! file of their format, and what the formats of the `image` crate share is in
//! `common`.

mod common;
mod gif;
mod heic;
mod jpeg;
mod png;
mod tiff;
mod webp;

use bytes::Bytes;
use serde::Deserialize;
use tracing::warn;

use crate::{
    error::{Error, Result},
    image::{Image, Orientation, Shape},
    processor::guard,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SourceFormat {
    Jpeg,
    Png,
    Gif,
    Webp,
    Heic,
    Tiff,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum OutputFormat {
    Jpeg,
    Png,
    Webp,
}

impl SourceFormat {
    pub const ALL: [Self; 6] = [
        Self::Jpeg,
        Self::Png,
        Self::Gif,
        Self::Webp,
        Self::Heic,
        Self::Tiff,
    ];

    /// In the config.
    pub fn name(self) -> &'static str {
        match self {
            Self::Jpeg => "jpeg",
            Self::Png => "png",
            Self::Gif => "gif",
            Self::Webp => "webp",
            Self::Heic => "heic",
            Self::Tiff => "tiff",
        }
    }
}

impl OutputFormat {
    pub const ALL: [Self; 3] = [Self::Jpeg, Self::Png, Self::Webp];

    /// In the config, in URLs and file names, and after `image/` in a MIME type.
    pub fn name(self) -> &'static str {
        match self {
            Self::Jpeg => "jpeg",
            Self::Png => "png",
            Self::Webp => "webp",
        }
    }

    /// Used when neither the variant nor the bucket sets one. PNG has none.
    pub fn default_quality(self) -> Option<u8> {
        match self {
            Self::Jpeg => Some(jpeg::DEFAULT_QUALITY),
            Self::Webp => Some(webp::DEFAULT_QUALITY),
            Self::Png => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ImageInfo {
    pub format: SourceFormat,
    /// After EXIF orientation, like `height`.
    pub width: u32,
    pub height: u32,
    /// May be transparent, according to the header.
    pub alpha: bool,
    /// Estimated memory of decoding and turning, in bytes. Depends on details
    /// of the file, so it cannot be calculated from the other fields.
    pub decode_memory: u64,
}

impl ImageInfo {
    /// What `Job::max_pixels` limits.
    pub fn pixels(&self) -> u64 {
        u64::from(self.width) * u64::from(self.height)
    }
}

/// A source whose header was read.
pub struct Inspected {
    pub decoder: &'static dyn Decoder,
    pub info: ImageInfo,
}

/// What is known before decoding.
#[derive(Clone, Copy, Debug)]
pub struct Header {
    /// Of the decoded pixels, before `orientation` is applied.
    pub shape: Shape,
    pub orientation: Orientation,
    /// Peak memory of `Decoder::decode`, including the result.
    pub memory: u64,
}

impl Header {
    /// Peak memory until the picture is decoded and turned.
    pub fn decode_memory(&self) -> u64 {
        let held = self.shape.bytes();
        self.memory.max(match self.orientation.swaps_sides() {
            true => held.saturating_mul(2),
            false => held,
        })
    }
}

pub struct Decoded {
    pub image: Image,
    /// What is still to be applied.
    pub orientation: Orientation,
    /// ICC.
    pub profile: Option<Vec<u8>>,
}

/// Real profiles have up to a few megabytes. The size comes from the file, and the
/// memory for a copy of it is not limited by the size of the picture.
const MAX_PROFILE: usize = 16 << 20;

/// Without its profile, the image counts as sRGB, as with a damaged one.
fn is_usable_profile(size: usize) -> bool {
    let is_usable = size <= MAX_PROFILE;
    if !is_usable {
        warn!(size, "ignoring a color profile: too large");
    }
    is_usable
}

/// How a codec can share the work on one image between threads. The result is
/// always the same.
#[derive(Clone, Copy, Debug)]
pub struct Parallel {
    /// More than these would have nothing to do.
    pub threads: usize,
    /// What every thread but the first one adds to the memory.
    pub memory: u64,
}

impl Parallel {
    const NO: Self = Self {
        threads: 1,
        memory: 0,
    };
}

pub trait Decoder: Sync {
    fn format(&self) -> SourceFormat;
    fn matches(&self, head: &[u8]) -> bool;
    /// Does not decode pixels.
    fn header(&self, data: &[u8]) -> Result<Header>;
    fn parallel(&self, _data: &[u8]) -> Result<Parallel> {
        Ok(Parallel::NO)
    }
    /// On at most `threads` threads, with the one of the caller.
    fn decode(&self, data: &[u8], threads: usize) -> Result<Decoded>;
}

pub trait Encoder: Sync {
    fn format(&self) -> OutputFormat;
    fn max_side(&self) -> u32;
    fn supports_alpha(&self) -> bool;
    /// Working memory of `encode`, without the image itself.
    fn memory(&self, shape: Shape, quality: Option<u8>) -> u64;
    /// Size of the result, for photos. Noise can need more.
    fn result(&self, shape: Shape, quality: Option<u8>) -> u64;
    fn parallel(&self, _shape: Shape) -> Parallel {
        Parallel::NO
    }
    /// An image with alpha is passed only if `supports_alpha`. On at most
    /// `threads` threads, with the one of the caller.
    fn encode(&self, image: &Image, quality: Option<u8>, threads: usize) -> Result<Vec<u8>>;
}

const DECODERS: [&dyn Decoder; 6] = [
    &jpeg::Jpeg,
    &png::Png,
    &gif::Gif,
    &webp::Webp,
    &heic::Heic,
    &tiff::Tiff,
];
const ENCODERS: [&dyn Encoder; 3] = [&jpeg::Jpeg, &png::Png, &webp::Webp];

pub fn decoder(head: &[u8]) -> Option<&'static dyn Decoder> {
    DECODERS.into_iter().find(|decoder| decoder.matches(head))
}

pub fn encoder(format: OutputFormat) -> &'static dyn Encoder {
    ENCODERS
        .into_iter()
        .find(|encoder| encoder.format() == format)
        .expect("every output format has an encoder")
}

/// Recognises the format by its first bytes. Never fails, never waits.
///
/// 64 bytes are enough for every usual file.
pub fn detect(head: &[u8]) -> Option<SourceFormat> {
    decoder(head).map(Decoder::format)
}

/// Reads the header only. Dimensions are after EXIF orientation.
pub fn probe(data: &[u8]) -> Result<ImageInfo> {
    inspect(data).map(|source| source.info)
}

pub fn inspect(data: &[u8]) -> Result<Inspected> {
    let decoder = decoder(data).ok_or(Error::UnsupportedFormat)?;
    let header = guard(|| decoder.header(data))?;
    let info = describe(decoder.format(), &header)?;
    Ok(Inspected { decoder, info })
}

/// After this many parts, a file is damaged on purpose.
const MAX_PARTS: usize = 16;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Probe {
    Done(ImageInfo),
    /// Read 64 KiB from here, or up to the end of the file, and ask again with
    /// this part too.
    Missing(u64),
}

/// Like [`probe`], for a TIFF that is not in memory: its description can be
/// anywhere. Other formats are `UnsupportedFormat`.
///
/// Never reads by itself. `size` is the one of the file, and `parts` are pieces of
/// it and where they start.
pub fn probe_parts(size: u64, parts: &[(u64, Bytes)]) -> Result<Probe> {
    let parts: Vec<_> = parts.iter().map(|(at, part)| (*at, &part[..])).collect();
    let Some((_, head)) = parts.iter().find(|(position, _)| *position == 0) else {
        return Ok(Probe::Missing(0));
    };
    if detect(head) != Some(SourceFormat::Tiff) {
        return Err(Error::UnsupportedFormat);
    }

    let file = tiff::Parts {
        size,
        parts: &parts,
    };
    match tiff::Layout::read(&file) {
        Ok(layout) => describe(SourceFormat::Tiff, &layout.header()).map(Probe::Done),
        Err(tiff::Stop::Failed(err)) => Err(err),
        Err(tiff::Stop::Missing(_)) if parts.len() >= MAX_PARTS => {
            Err(Error::invalid("the TIFF is spread over too many places"))
        }
        Err(tiff::Stop::Missing(position)) => Ok(Probe::Missing(position)),
    }
}

fn describe(format: SourceFormat, header: &Header) -> Result<ImageInfo> {
    if header.shape.pixels() == 0 {
        return Err(Error::invalid("the image has no pixels"));
    }

    let shape = header.orientation.apply(header.shape);
    Ok(ImageInfo {
        format,
        width: shape.width,
        height: shape.height,
        alpha: shape.alpha,
        decode_memory: header.decode_memory(),
    })
}

/// `pixels` × `bytes`, for constants that are not whole numbers.
fn memory(pixels: u64, bytes: f64) -> u64 {
    (pixels as f64 * bytes).ceil() as u64
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_by_signature() {
        let heic = |major: &[u8; 4], compatible: &[u8]| {
            let mut data = (16 + compatible.len() as u32).to_be_bytes().to_vec();
            data.extend(b"ftyp");
            data.extend(major);
            data.extend([0; 4]);
            data.extend(compatible);
            data
        };

        for (head, format) in [
            (&b"\xff\xd8\xff\xe0"[..], Some(SourceFormat::Jpeg)),
            (b"\x89PNG\r\n\x1a\n", Some(SourceFormat::Png)),
            (b"GIF87a", Some(SourceFormat::Gif)),
            (b"GIF89a", Some(SourceFormat::Gif)),
            (b"RIFF\x10\0\0\0WEBPVP8 ", Some(SourceFormat::Webp)),
            (b"RIFF\x10\0\0\0WAVEfmt ", None),
            (&heic(b"heic", b"mif1heic"), Some(SourceFormat::Heic)),
            (&heic(b"mif1", b"mif1heic"), Some(SourceFormat::Heic)),
            (&heic(b"avif", b"mif1miaf"), None),
            (&heic(b"mif1", b"avifmiaf"), None),
            (&heic(b"isom", b"mp42"), None),
            (b"II*\0\x08\0\0\0", Some(SourceFormat::Tiff)),
            (b"MM\0*\0\0\0\x08", Some(SourceFormat::Tiff)),
            (b"II+\0\x08\0\0\0", Some(SourceFormat::Tiff)),
            (b"MM\0+\0\x08\0\0", Some(SourceFormat::Tiff)),
            // A raw photo of a Canon camera.
            (b"II*\0\x10\0\0\0CR\x02\0", None),
            (b"", None),
            (b"\xff", None),
            (b"<svg xmlns=", None),
        ] {
            assert_eq!(detect(head), format, "{head:?}");
        }
    }

    #[test]
    fn the_largest_sides_can_be_encoded() {
        let encode = |format, width, height| {
            let image = Image::zeroed(Shape::new(width, height, false));
            encoder(format).encode(&image, None, 1)
        };

        for format in OutputFormat::ALL {
            let side = encoder(format).max_side();
            for size in [(side, 1), (1, side)] {
                let info = probe(&encode(format, size.0, size.1).unwrap()).unwrap();
                assert_eq!((info.width, info.height), size, "{format:?}");
            }

            // The limit of PNG is our own choice.
            if format != OutputFormat::Png {
                assert!(encode(format, side + 1, 1).is_err(), "{format:?}");
                assert!(encode(format, 1, side + 1).is_err(), "{format:?}");
            }
        }
    }

    #[test]
    fn every_source_format_has_a_decoder() {
        assert_eq!(DECODERS.map(Decoder::format), SourceFormat::ALL);
    }

    #[test]
    fn formats_in_the_config() {
        let source = |text| serde_json::from_value::<SourceFormat>(serde_json::json!(text));
        assert_eq!(source("heic").unwrap(), SourceFormat::Heic);
        assert!(source("HEIC").is_err());
        assert!(source("*").is_err());

        let output = |text| serde_json::from_value::<OutputFormat>(serde_json::json!(text));
        assert_eq!(output("webp").unwrap(), OutputFormat::Webp);
        assert!(output("gif").is_err());
    }

    #[test]
    fn every_output_format_has_an_encoder() {
        for format in OutputFormat::ALL {
            assert_eq!(encoder(format).format(), format);
        }
    }
}
