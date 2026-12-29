use std::io::Cursor;

use image::{
    ColorType, ExtendedColorType, ImageDecoder, ImageEncoder, Limits,
    codecs::png::{PngDecoder, PngEncoder},
};

use super::{
    Decoded, Decoder, Encoder, Header, MAX_PROFILE, OutputFormat, SourceFormat,
    common::{self, decode_error},
    memory,
};
use crate::{
    error::{Error, Result},
    image::{Image, Shape},
};

/// Compressed profiles and texts may not grow beyond this.
const MAX_METADATA: u64 = MAX_PROFILE as u64;
/// Bytes per pixel, measured plus 10%. See `benches/constants.rs`. The encoder
/// collects the compressed data twice, in growing buffers.
const ENCODE: f64 = 10.0;

pub struct Png;

fn open(data: &[u8]) -> Result<PngDecoder<Cursor<&[u8]>>> {
    let mut limits = Limits::no_limits();
    limits.max_alloc = Some(MAX_METADATA);
    PngDecoder::with_limits(Cursor::new(data), limits).map_err(decode_error)
}

impl Decoder for Png {
    fn format(&self) -> SourceFormat {
        SourceFormat::Png
    }

    fn matches(&self, head: &[u8]) -> bool {
        head.starts_with(b"\x89PNG\r\n\x1a\n")
    }

    fn header(&self, data: &[u8]) -> Result<Header> {
        let mut decoder = open(data)?;
        let shape = common::shape(&decoder);

        // 16 bits are decoded into a buffer of their own.
        let bytes = match decoder.color_type() {
            ColorType::L8 | ColorType::Rgb8 => 4.0,
            ColorType::La8 | ColorType::Rgba8 => 5.0,
            ColorType::L16 => 5.5,
            ColorType::La16 => 9.0,
            ColorType::Rgb16 => 10.0,
            _ => 12.0,
        };

        Ok(Header {
            shape,
            orientation: common::orientation(&mut decoder),
            memory: memory(shape.pixels(), bytes),
        })
    }

    fn decode(&self, data: &[u8], _threads: usize) -> Result<Decoded> {
        common::decode(open(data)?, u64::MAX)
    }
}

impl Encoder for Png {
    fn format(&self) -> OutputFormat {
        OutputFormat::Png
    }

    /// Our own choice, the same as for JPEG. The format allows 2^31 - 1.
    fn max_side(&self) -> u32 {
        65535
    }

    fn supports_alpha(&self) -> bool {
        true
    }

    fn memory(&self, shape: Shape, _quality: Option<u8>) -> u64 {
        memory(shape.pixels(), ENCODE)
    }

    /// At most the pixels, only noise comes close to that.
    fn result(&self, shape: Shape, _quality: Option<u8>) -> u64 {
        shape.bytes()
    }

    fn encode(&self, image: &Image, _quality: Option<u8>, _threads: usize) -> Result<Vec<u8>> {
        let (width, height) = image.shape().size();
        let color = match image.shape().alpha {
            true => ExtendedColorType::Rgba8,
            false => ExtendedColorType::Rgb8,
        };
        let mut out = Vec::new();

        PngEncoder::new(&mut out)
            .write_image(image.data(), width, height, color)
            .map_err(|err| Error::Encode(err.into()))?;
        Ok(out)
    }
}
