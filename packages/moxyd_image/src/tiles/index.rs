//! The start of the file: what it holds, and where every tile is.

use std::ops::Range;

use super::{Tile, Tiles, check_size};
use crate::{
    error::{Error, Result},
    formats::OutputFormat,
};

const MAGIC: &[u8; 4] = b"TILE";
const VERSION: u8 = 1;
/// Everything before the offsets.
const HEAD_LEN: usize = 16;
const OFFSET_LEN: u64 = 4;

/// Of a file with tiles. Read from its start, and then tells where a tile is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TileIndex {
    format: OutputFormat,
    tiles: Tiles,
    /// Where every tile starts, and where the last one ends.
    offsets: Vec<u32>,
}

impl TileIndex {
    /// For tiles with these sizes, in the order of the file.
    pub fn new(
        format: OutputFormat,
        tiles: Tiles,
        sizes: impl ExactSizeIterator<Item = usize>,
    ) -> Result<Self> {
        debug_assert_eq!(sizes.len() as u64, tiles.count());
        let mut end = index_len(tiles);
        let mut offsets = Vec::with_capacity(sizes.len() + 1);
        offsets.push(offset(end)?);
        for size in sizes {
            end += size as u64;
            offsets.push(offset(end)?);
        }
        Ok(Self {
            format,
            tiles,
            offsets,
        })
    }

    /// How many bytes at the start of a file with `size` bytes belong to the
    /// index. `start` is what is there already, at least 16 bytes.
    pub fn len_in(start: &[u8], size: u64) -> Result<u64> {
        let (_, tiles) = head(start)?;
        let len = index_len(tiles);
        match len < size {
            true => Ok(len),
            false => Err(damaged("shorter than its index")),
        }
    }

    /// Reads the index of a file with `size` bytes. `start` can be longer than
    /// it, see [`len_in`](Self::len_in).
    pub fn read(start: &[u8], size: u64) -> Result<Self> {
        let (format, tiles) = head(start)?;
        // Not above the length of `start`, so nothing large is allocated for a
        // damaged file.
        let len = Self::len_in(start, size)?;
        let offsets = usize::try_from(len)
            .ok()
            .and_then(|len| start.get(HEAD_LEN..len))
            .ok_or_else(|| damaged("the index is cut off"))?;
        let offsets: Vec<u32> = offsets
            .as_chunks()
            .0
            .iter()
            .map(|bytes| u32::from_be_bytes(*bytes))
            .collect();

        let first = offsets.first().copied().map(u64::from);
        let last = offsets.last().copied().map(u64::from);
        if first != Some(len) || last != Some(size) || !offsets.is_sorted_by(|a, b| a < b) {
            return Err(damaged("the offsets are wrong"));
        }
        Ok(Self {
            format,
            tiles,
            offsets,
        })
    }

    pub fn write(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(HEAD_LEN + self.offsets.len() * OFFSET_LEN as usize);
        out.extend(MAGIC);
        out.push(VERSION);
        out.push(format_number(self.format));
        // At most `MAX_SIDE`.
        out.extend((self.tiles.size as u16).to_be_bytes());
        out.extend(self.tiles.width.to_be_bytes());
        out.extend(self.tiles.height.to_be_bytes());
        for offset in &self.offsets {
            out.extend(offset.to_be_bytes());
        }
        debug_assert_eq!(out.len() as u64, index_len(self.tiles));
        out
    }

    pub fn format(&self) -> OutputFormat {
        self.format
    }

    pub fn tiles(&self) -> Tiles {
        self.tiles
    }

    /// The bytes of a tile in the file. `None` if the image has no such tile.
    pub fn find(&self, tile: Tile) -> Option<Range<u64>> {
        let position = usize::try_from(self.tiles.position(tile)?).ok()?;
        let [start, end] = *self.offsets.get(position..)?.first_chunk()?;
        Some(start.into()..end.into())
    }
}

/// With one offset more than there are tiles.
fn index_len(tiles: Tiles) -> u64 {
    HEAD_LEN as u64 + (tiles.count() + 1) * OFFSET_LEN
}

fn offset(position: u64) -> Result<u32> {
    u32::try_from(position)
        .map_err(|_| Error::TooLarge("all tiles together have more than 4 GiB".into()))
}

fn head(start: &[u8]) -> Result<(OutputFormat, Tiles)> {
    let head: &[u8; HEAD_LEN] = start
        .first_chunk()
        .ok_or_else(|| damaged("shorter than its head"))?;
    let [m0, m1, m2, m3, version, format, s0, s1, sides @ ..] = *head;
    if [m0, m1, m2, m3] != *MAGIC {
        return Err(damaged("not a file with tiles"));
    }
    if version != VERSION {
        return Err(damaged(&format!("unknown version {version}")));
    }
    let format = OutputFormat::ALL
        .into_iter()
        .find(|known| format_number(*known) == format)
        .ok_or_else(|| damaged(&format!("unknown format {format}")))?;

    let [w0, w1, w2, w3, h0, h1, h2, h3] = sides;
    let size = u32::from(u16::from_be_bytes([s0, s1]));
    let width = u32::from_be_bytes([w0, w1, w2, w3]);
    let height = u32::from_be_bytes([h0, h1, h2, h3]);
    if check_size(size).is_err() || width == 0 || height == 0 {
        return Err(damaged("impossible sizes"));
    }
    Ok((format, Tiles::new(size, (width, height))))
}

/// Stored in files, so these never change.
fn format_number(format: OutputFormat) -> u8 {
    match format {
        OutputFormat::Jpeg => 1,
        OutputFormat::Png => 2,
        OutputFormat::Webp => 3,
    }
}

fn damaged(reason: &str) -> Error {
    Error::invalid(format!("damaged tiles: {reason}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 600x300 in tiles of 512: one tile, then two.
    const SAMPLE: &[u8] = b"TILE\x01\x03\x02\x00\0\0\x02\x58\0\0\x01\x2c\
        \0\0\0\x20\0\0\0\x23\0\0\0\x24\0\0\0\x26\
        abcdef";

    #[test]
    fn a_fixed_sample_can_always_be_read() {
        let size = SAMPLE.len() as u64;
        assert_eq!(TileIndex::len_in(&SAMPLE[..16], size).unwrap(), 32);
        let index = TileIndex::read(&SAMPLE[..32], size).unwrap();
        assert_eq!(index, TileIndex::read(SAMPLE, size).unwrap());
        assert_eq!(index.format(), OutputFormat::Webp);
        assert_eq!(index.tiles(), Tiles::new(512, (600, 300)));

        let tile = |z, x, y| {
            let range = index.find(Tile { z, x, y })?;
            Some(&SAMPLE[range.start as usize..range.end as usize])
        };
        assert_eq!(tile(0, 0, 0), Some(&b"abc"[..]));
        assert_eq!(tile(1, 0, 0), Some(&b"d"[..]));
        assert_eq!(tile(1, 1, 0), Some(&b"ef"[..]));
        for (z, x, y) in [(0, 1, 0), (1, 2, 0), (1, 0, 1), (2, 0, 0)] {
            assert_eq!(tile(z, x, y), None);
        }

        let sizes = [3, 1, 2].into_iter();
        let written = TileIndex::new(index.format(), index.tiles(), sizes).unwrap();
        assert_eq!(written.write(), SAMPLE[..32]);
    }

    #[test]
    fn lengths_of_the_specification() {
        for (image, expected) in [((4284, 5712), 628), ((5735, 8268), 1148)] {
            assert_eq!(index_len(Tiles::new(512, image)), expected);
        }
    }

    #[test]
    fn more_than_4_gib_are_too_large() {
        let tiles = Tiles::new(512, (600, 300));
        let new = |last| {
            let sizes = [3, 1, last].into_iter();
            TileIndex::new(OutputFormat::Png, tiles, sizes)
        };
        let most = u32::MAX as usize - 32 - 4;
        assert!(new(most).is_ok());
        assert!(matches!(new(most + 1), Err(Error::TooLarge(_))));
    }

    #[test]
    fn damaged_files() {
        let with = |position: usize, byte: u8| {
            let mut data = SAMPLE.to_vec();
            data[position] = byte;
            data
        };
        let mut damaged: Vec<_> = (0..SAMPLE.len())
            .map(|len| SAMPLE[..len].to_vec())
            .collect();
        damaged.extend([
            [SAMPLE, b"!"].concat(),
            with(0, b't'),
            with(4, 2),
            with(5, 0),
            with(5, 4),
            // Size, width and height.
            with(6, 0),
            with(6, 5),
            with(8, 255),
            with(10, 0xff),
            // Offsets: the first one, equal, falling, beyond the end.
            with(19, 0x21),
            with(23, 0x20),
            with(23, 0x24),
            with(23, 0x25),
            with(24, 1),
            with(31, 0x27),
        ]);
        let mut empty = with(10, 0);
        empty[11] = 0;
        damaged.push(empty);

        for data in damaged {
            let result = TileIndex::read(&data, data.len() as u64);
            assert!(matches!(result, Err(Error::InvalidImage(_))), "{data:?}");
        }
        // The start of a file that goes on, but too little of it.
        assert!(TileIndex::read(&SAMPLE[..31], SAMPLE.len() as u64).is_err());
    }
}
