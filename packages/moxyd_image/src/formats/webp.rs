use std::io::Cursor;

use image::codecs::webp::WebPDecoder;
use oxideav_webp::EncodeOptions;

use super::{
    Decoded, Decoder, Encoder, Header, OutputFormat, Parallel, SourceFormat,
    common::{self, decode_error},
    memory,
};
use crate::{
    error::{Error, Result},
    image::{Image, Shape},
};

pub const DEFAULT_QUALITY: u8 = 75;

/// A side is stored in 14 bits. See RFC 9649 for WebP and VP8L, and RFC 6386
/// for VP8.
const SIDE_BITS: u32 = 14;
const MAX_SIDE: u32 = (1 << SIDE_BITS) - 1;

pub struct Webp;

fn open(data: &[u8]) -> Result<WebPDecoder<Cursor<&[u8]>>> {
    WebPDecoder::new(Cursor::new(data)).map_err(decode_error)
}

impl Decoder for Webp {
    fn format(&self) -> SourceFormat {
        SourceFormat::Webp
    }

    fn matches(&self, head: &[u8]) -> bool {
        head.starts_with(b"RIFF") && head.get(8..12) == Some(b"WEBP")
    }

    fn header(&self, data: &[u8]) -> Result<Header> {
        let mut decoder = open(data)?;
        let shape = common::shape(&decoder);

        let picture = Picture::read(data.get(12..).unwrap_or_default());

        // Bytes per pixel, measured plus 10%.
        let bytes = if decoder.has_animation() {
            13.2
        } else if picture.lossless {
            7.7
        } else if shape.alpha {
            11.6
        } else {
            5.5
        };

        Ok(Header {
            shape,
            orientation: common::orientation(&mut decoder),
            memory: memory(shape.pixels().max(picture.pixels), bytes),
        })
    }

    fn decode(&self, data: &[u8], _threads: usize) -> Result<Decoded> {
        common::decode(open(data)?, u64::MAX)
    }
}

/// The coded picture has a size of its own. The decoder compares it with the
/// size of the file only after decoding.
#[derive(Default)]
struct Picture {
    pixels: u64,
    lossless: bool,
}

impl Picture {
    /// Reads chunks up to the first picture.
    fn read(mut chunks: &[u8]) -> Self {
        while let Some((header, rest)) = chunks.split_first_chunk::<8>() {
            let [kind @ .., a, b, c, d] = header;
            let len = u32::from_le_bytes([*a, *b, *c, *d]) as usize;

            match kind {
                b"ANMF" => {
                    // Position, size, duration and flags of the frame come
                    // first, then its own chunks.
                    chunks = rest.get(16..).unwrap_or_default();
                    continue;
                }
                b"VP8 " => {
                    // After the frame tag and the start code, 3 bytes each.
                    let Some(&[w0, w1, h0, h1]) = rest.get(6..10).and_then(|b| b.first_chunk())
                    else {
                        break;
                    };
                    // The upper 2 bits are a hint for scaling.
                    let side = |low, high| {
                        u64::from(u32::from(u16::from_le_bytes([low, high])) & MAX_SIDE)
                    };
                    return Self {
                        pixels: side(w0, w1) * side(h0, h1),
                        lossless: false,
                    };
                }
                b"VP8L" => {
                    // After the signature, 1 byte.
                    let Some(&bits) = rest.get(1..5).and_then(|b| b.first_chunk()) else {
                        break;
                    };
                    let bits = u32::from_le_bytes(bits);
                    // Stored as one less.
                    let side = |bits| u64::from(bits & MAX_SIDE) + 1;
                    return Self {
                        pixels: side(bits) * side(bits >> SIDE_BITS),
                        lossless: true,
                    };
                }
                _ => {}
            }
            // Chunks have an even length.
            chunks = rest.get(len + len % 2..).unwrap_or_default();
        }
        Self::default()
    }
}

impl Encoder for Webp {
    fn format(&self) -> OutputFormat {
        OutputFormat::Webp
    }

    fn max_side(&self) -> u32 {
        MAX_SIDE
    }

    fn supports_alpha(&self) -> bool {
        true
    }

    /// Measured plus 10%, see `benches/constants.rs`.
    fn memory(&self, shape: Shape, quality: Option<u8>) -> u64 {
        // Up to this size the encoder tries harder to compress transparency.
        const THOROUGH_ALPHA: u64 = 4 << 20;

        let bytes = match quality.unwrap_or(DEFAULT_QUALITY) {
            _ if shape.alpha && shape.pixels() <= THOROUGH_ALPHA => 63.0,
            _ if shape.alpha => 24.0,
            0..=75 => 11.0,
            76..=85 => 13.0,
            86..=90 => 15.0,
            _ => 26.0,
        };
        memory(shape.pixels(), bytes)
    }

    /// Measured plus 10%, see `benches/constants.rs`.
    fn result(&self, shape: Shape, quality: Option<u8>) -> u64 {
        let bytes = match quality.unwrap_or(DEFAULT_QUALITY) {
            ..=90 => 0.4,
            _ => 0.75,
        };
        memory(shape.pixels(), bytes)
    }

    /// Rows of blocks are encoded at the same time, each one some blocks behind
    /// the row above.
    fn parallel(&self, shape: Shape) -> Parallel {
        const BLOCK: u32 = 16;
        const BEHIND: u32 = 4;

        let rows = shape.height.div_ceil(BLOCK);
        let started = shape.width.div_ceil(BLOCK * BEHIND);
        // Bytes per pixel, measured plus 10%, see `tests/memory.rs`.
        let bytes = if shape.alpha { 7.0 } else { 0.7 };
        Parallel {
            threads: rows.min(started) as usize,
            memory: memory(shape.pixels(), bytes),
        }
    }

    fn encode(&self, image: &Image, quality: Option<u8>, threads: usize) -> Result<Vec<u8>> {
        let (width, height) = image.shape().size();
        let options = EncodeOptions::default()
            .with_quality(quality.unwrap_or(DEFAULT_QUALITY).into())
            .with_threads(threads);

        match image.shape().alpha {
            true => oxideav_webp::encode_rgba8(width, height, image.data(), &options),
            false => oxideav_webp::encode_rgb8(width, height, image.data(), &options),
        }
        .map_err(|err| Error::Encode(err.into()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The decoder allocates for the coded picture, whatever the file says.
    #[test]
    fn counts_the_coded_picture() {
        let webp = |chunks: &[&[u8]]| {
            let body = chunks.concat();
            let len = (body.len() as u32 + 4).to_le_bytes();
            [&b"RIFF"[..], &len, b"WEBP", &body].concat()
        };
        // A canvas of 1x1 and a key frame that says 16383x16383.
        let data = webp(&[
            b"VP8X\x0a\0\0\0\0\0\0\0\0\0\0\0\0\0",
            b"VP8 \x0a\0\0\0\x10\0\0\x9d\x01\x2a\xff\x3f\xff\x3f",
        ]);

        let header = Webp.header(&data).unwrap();
        assert_eq!(header.shape.size(), (1, 1));
        assert!(header.memory > 16383 * 16383 * 5);
    }
}
