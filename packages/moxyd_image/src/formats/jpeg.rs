use std::io::Cursor;

use image::{
    ExtendedColorType,
    codecs::jpeg::{JpegDecoder, JpegEncoder},
};

use super::{
    Decoded, Decoder, Encoder, Header, OutputFormat, SourceFormat,
    common::{self, decode_error},
    memory,
};
use crate::{
    error::{Error, Result},
    image::{Image, Shape},
};

/// Bytes per pixel, measured plus 10%. See `benches/constants.rs`.
const DECODE: f64 = 4.0;
/// The pixels and row buffers alone, without the copy of the file that the
/// decoder makes. Matters for small pictures in large files.
const PIXELS: f64 = 3.3;
/// A progressive file keeps every coefficient until the last scan.
const COEFFICIENT: f64 = 2.2;

pub const DEFAULT_QUALITY: u8 = 80;

pub struct Jpeg;

impl Decoder for Jpeg {
    fn format(&self) -> SourceFormat {
        SourceFormat::Jpeg
    }

    fn matches(&self, head: &[u8]) -> bool {
        head.starts_with(&[0xff, 0xd8, 0xff])
    }

    fn header(&self, data: &[u8]) -> Result<Header> {
        let layout = Layout::read(data)?;
        // The decoder copies what it gets.
        let head = &data[..layout.header_len];
        let mut decoder = JpegDecoder::new(Cursor::new(head)).map_err(decode_error)?;
        let shape = common::shape(&decoder);

        let coefficients = match layout.buffered {
            true => memory(shape.pixels(), COEFFICIENT * layout.samples),
            false => 0,
        };
        let pixels =
            memory(shape.pixels(), DECODE).max(memory(shape.pixels(), PIXELS) + data.len() as u64);

        Ok(Header {
            shape,
            orientation: common::orientation(&mut decoder),
            memory: pixels + coefficients,
        })
    }

    fn decode(&self, data: &[u8], _threads: usize) -> Result<Decoded> {
        // The decoder fills what is missing with gray.
        if !is_complete(data) {
            return Err(Error::invalid("the JPEG is truncated"));
        }
        let decoder = JpegDecoder::new(Cursor::new(data)).map_err(decode_error)?;
        common::decode(decoder, u64::MAX)
    }
}

impl Encoder for Jpeg {
    fn format(&self) -> OutputFormat {
        OutputFormat::Jpeg
    }

    /// Sides are stored in 16 bits.
    fn max_side(&self) -> u32 {
        u16::MAX.into()
    }

    fn supports_alpha(&self) -> bool {
        false
    }

    /// Measured plus 10%, see `benches/constants.rs`.
    fn memory(&self, shape: Shape, quality: Option<u8>) -> u64 {
        let bytes = match quality.unwrap_or(DEFAULT_QUALITY) {
            ..=90 => 1.0,
            _ => 2.9,
        };
        memory(shape.pixels(), bytes)
    }

    /// Measured plus 10%, see `benches/constants.rs`.
    fn result(&self, shape: Shape, quality: Option<u8>) -> u64 {
        let bytes = match quality.unwrap_or(DEFAULT_QUALITY) {
            ..=90 => 0.55,
            _ => 1.5,
        };
        memory(shape.pixels(), bytes)
    }

    fn encode(&self, image: &Image, quality: Option<u8>, _threads: usize) -> Result<Vec<u8>> {
        let quality = quality.unwrap_or(DEFAULT_QUALITY);
        let (width, height) = image.shape().size();
        let mut out = Vec::new();

        JpegEncoder::new_with_quality(&mut out, quality)
            .encode(image.data(), width, height, ExtendedColorType::Rgb8)
            .map_err(|err| Error::Encode(err.into()))?;
        Ok(out)
    }
}

// Markers, the byte after `ff`. See ITU-T T.81, table B.1:
// https://www.w3.org/Graphics/JPEG/itu-t81.pdf

/// Start of a frame: the size and the components. The kind of the frame decides
/// which one of the range is used.
const SOF_FIRST: u8 = 0xc0;
const SOF_LAST: u8 = 0xcf;
/// Inside of that range, but not frames: Huffman tables, a reserved marker and
/// settings of arithmetic coding.
const DHT: u8 = 0xc4;
const JPG: u8 = 0xc8;
const DAC: u8 = 0xcc;
/// Restart markers inside of compressed data.
const RST_FIRST: u8 = 0xd0;
/// Start and end of the image.
const SOI: u8 = 0xd8;
const EOI: u8 = 0xd9;
/// Start of a scan. Compressed data follows.
const SOS: u8 = 0xda;
/// Temporary use in arithmetic coding, has no contents.
const TEM: u8 = 0x01;
/// Not a marker: `ff 00` is the byte `ff` in compressed data.
const STUFFED: u8 = 0x00;
/// Any number of these can stand before a marker.
const FILL: u8 = 0xff;

/// Frames come in groups of four: baseline, extended, progressive, lossless.
fn is_progressive(sof: u8) -> bool {
    sof & 3 == 2
}

/// What the decoder does not tell.
pub struct Layout {
    /// Everything before the compressed data.
    header_len: usize,
    /// More than one scan, so the decoder has to collect all coefficients.
    pub buffered: bool,
    /// Samples per pixel: 1.5 for 4:2:0, 3 for 4:4:4.
    samples: f64,
}

impl Layout {
    pub fn read(data: &[u8]) -> Result<Self> {
        let mut frame = None;

        for (marker, body, end) in Segments::new(data) {
            match marker {
                SOF_FIRST..=SOF_LAST if ![DHT, JPG, DAC].contains(&marker) => {
                    // Precision (1 byte), height (2), width (2) and the number
                    // of components (1) come first. A component has an id, its
                    // sampling factors in 4 bits each, and a table.
                    let components = body.get(6..).unwrap_or_default().as_chunks::<3>().0;
                    let factors = components
                        .iter()
                        .map(|c| (u32::from(c[1] >> 4), u32::from(c[1] & 15)));
                    let (mut blocks, mut horizontal, mut vertical) = (0, 1, 1);
                    let mut count = 0;
                    for (h, v) in factors {
                        blocks += h * v;
                        horizontal = horizontal.max(h);
                        vertical = vertical.max(v);
                        count += 1;
                    }
                    let samples = f64::from(blocks) / f64::from(horizontal * vertical);
                    frame = Some((is_progressive(marker), count, samples));
                }
                SOS => {
                    let Some((progressive, count, samples)) = frame else {
                        break;
                    };
                    // The first byte is the number of components in this scan.
                    let in_scan = body.first().copied().unwrap_or(0);
                    return Ok(Self {
                        header_len: end,
                        buffered: progressive || in_scan < count,
                        samples,
                    });
                }
                _ => {}
            }
        }
        Err(Error::invalid("the JPEG has no picture"))
    }
}

/// Whether the end marker of the picture is there. An embedded thumbnail has
/// its own, but inside a segment, which is skipped.
pub fn is_complete(data: &[u8]) -> bool {
    Segments::new(data).any(|(marker, ..)| marker == EOI)
}

/// Markers with their contents and the position after them. Compressed data is
/// skipped: there `ff` is followed by `00` or a restart marker.
struct Segments<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> Segments<'a> {
    fn new(data: &'a [u8]) -> Self {
        // After SOI.
        Self { data, pos: 2 }
    }
}

impl<'a> Iterator for Segments<'a> {
    type Item = (u8, &'a [u8], usize);

    fn next(&mut self) -> Option<Self::Item> {
        loop {
            let rest = self.data.get(self.pos..)?;
            self.pos += rest.iter().position(|&byte| byte == FILL)? + 1;

            match *self.data.get(self.pos)? {
                // The marker is still to come.
                FILL => {}
                STUFFED | TEM | RST_FIRST..=SOI => self.pos += 1,
                EOI => {
                    self.pos = self.data.len();
                    return Some((EOI, &[], self.pos));
                }
                marker => {
                    let start = self.pos + 1;
                    let len = self.data.get(start..start + 2)?;
                    let end = start + usize::from(u16::from_be_bytes([len[0], len[1]])).max(2);
                    let body = self.data.get(start + 2..end)?;
                    self.pos = end;
                    return Some((marker, body, end));
                }
            }
        }
    }
}
