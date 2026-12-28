use std::io::Cursor;

use image::codecs::gif::GifDecoder;

use super::{
    Decoded, Decoder, Header, SourceFormat,
    common::{self, decode_error},
    memory,
};
use crate::{
    error::{Error, Result},
    image::{Orientation, Shape},
};

/// Bytes per pixel, measured plus 10%.
const DECODE: f64 = 4.4;

pub struct Gif;

impl Decoder for Gif {
    fn format(&self) -> SourceFormat {
        SourceFormat::Gif
    }

    fn matches(&self, head: &[u8]) -> bool {
        head.starts_with(b"GIF87a") || head.starts_with(b"GIF89a")
    }

    fn header(&self, data: &[u8]) -> Result<Header> {
        let layout = Layout::read(data).ok_or_else(|| Error::invalid("the GIF has no picture"))?;
        let (width, height) = layout.screen;

        Ok(Header {
            shape: Shape::new(width.into(), height.into(), true),
            orientation: Orientation::NORMAL,
            memory: layout.memory(),
        })
    }

    fn decode(&self, data: &[u8], _threads: usize) -> Result<Decoded> {
        let max_memory = self.header(data)?.memory;
        let decoder = GifDecoder::new(Cursor::new(data)).map_err(decode_error)?;
        common::decode(decoder, max_memory)
    }
}

// Positions and markers of a GIF. Numbers have 2 bytes, the lower one first. See
// https://www.w3.org/Graphics/GIF/spec-gif89a.txt

/// Size of the screen, after the signature of 6 bytes.
const SCREEN_WIDTH: usize = 6;
const SCREEN_HEIGHT: usize = 8;
const SCREEN_FLAGS: usize = 10;
/// The global color table or the first block follows.
const HEADER_LEN: usize = 13;

/// Flag of the screen: there is a global color table.
const HAS_COLOR_TABLE: u8 = 0x80;
/// Bits of the flags with the size of the table: `n` means 2^(n+1) colors.
const COLOR_TABLE_SIZE: u8 = 0x07;
/// Red, green and blue.
const COLOR_LEN: usize = 3;

/// First byte of an extension. A label and blocks follow, up to an empty one.
const EXTENSION: u8 = 0x21;
/// First byte of a picture. Left, top, width and height follow.
const PICTURE: u8 = 0x2c;

/// The first picture does not have to fill the screen, and nothing stops it
/// from being larger. Then the decoder needs a second buffer.
struct Layout {
    screen: (u16, u16),
    left: u16,
    top: u16,
    frame: (u16, u16),
}

impl Layout {
    /// `None` if there is no picture.
    fn read(data: &[u8]) -> Option<Self> {
        let u16_at = |pos: usize| Some(u16::from_le_bytes([*data.get(pos)?, *data.get(pos + 1)?]));
        let screen = (u16_at(SCREEN_WIDTH)?, u16_at(SCREEN_HEIGHT)?);
        let flags = *data.get(SCREEN_FLAGS)?;

        let mut pos = HEADER_LEN;
        if flags & HAS_COLOR_TABLE != 0 {
            pos += COLOR_LEN << ((flags & COLOR_TABLE_SIZE) + 1);
        }

        loop {
            match *data.get(pos)? {
                EXTENSION => {
                    pos += 2;
                    loop {
                        let len = usize::from(*data.get(pos)?);
                        pos += len + 1;
                        if len == 0 {
                            break;
                        }
                    }
                }
                PICTURE => {
                    return Some(Self {
                        screen,
                        left: u16_at(pos + 1)?,
                        top: u16_at(pos + 3)?,
                        frame: (u16_at(pos + 5)?, u16_at(pos + 7)?),
                    });
                }
                _ => return None,
            }
        }
    }

    fn memory(&self) -> u64 {
        let pixels = |(width, height): (u16, u16)| u64::from(width) * u64::from(height);
        let direct = self.left == 0
            && self.frame.0 == self.screen.0
            && u32::from(self.top) + u32::from(self.frame.1) <= u32::from(self.screen.1);

        let extra = if direct { 0 } else { pixels(self.frame) };
        memory(pixels(self.screen) + extra, DECODE)
    }
}
