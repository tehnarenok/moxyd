//! An image in several sizes, cut into squares, for viewers that load only what
//! is on the screen. All tiles are in one file, see `SPEC.md`.

mod encode;
mod index;

pub use moxyd_types::Tile;

pub use self::{
    encode::{Encoding, encode},
    index::TileIndex,
};
use crate::error::{Error, Result};

const MIN_SIDE: u32 = 128;
const MAX_SIDE: u32 = 1024;

pub fn check_size(size: u32) -> Result<()> {
    match size {
        MIN_SIDE..=MAX_SIDE => Ok(()),
        _ => Err(Error::config(format!(
            "`tiles` must be from {MIN_SIDE} to {MAX_SIDE}, not {size}"
        ))),
    }
}

/// How an image is cut. Level 0 is the whole image in one tile, every next one
/// is twice as large.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Tiles {
    /// Side of a tile. Those on the right and at the bottom can be smaller.
    pub size: u32,
    /// Of the largest level.
    pub width: u32,
    pub height: u32,
}

impl Tiles {
    pub fn new(size: u32, (width, height): (u32, u32)) -> Self {
        Self {
            size,
            width,
            height,
        }
    }

    /// The largest level.
    pub fn max_zoom(self) -> u32 {
        // How many halvings it takes until the longer side is one tile.
        let tiles = self.width.max(self.height).div_ceil(self.size);
        tiles.next_power_of_two().ilog2()
    }

    /// Width and height of a level.
    fn level(self, z: u32) -> (u32, u32) {
        let shrink = |side: u32| side.div_ceil(1 << (self.max_zoom() - z));
        (shrink(self.width), shrink(self.height))
    }

    /// Columns and rows of a level.
    fn grid(self, z: u32) -> (u32, u32) {
        let (width, height) = self.level(z);
        (width.div_ceil(self.size), height.div_ceil(self.size))
    }

    /// Of all levels together.
    pub fn count(self) -> u64 {
        self.before(self.max_zoom() + 1)
    }

    /// Tiles of all levels below this one.
    fn before(self, z: u32) -> u64 {
        let grids = (0..z).map(|z| self.grid(z));
        grids.map(|(x, y)| u64::from(x) * u64::from(y)).sum()
    }

    /// Position in the file. `None` if the image has no such tile.
    fn position(self, Tile { z, x, y }: Tile) -> Option<u64> {
        if z > self.max_zoom() {
            return None;
        }
        let (columns, rows) = self.grid(z);
        (x < columns && y < rows)
            .then(|| self.before(z) + u64::from(y) * u64::from(columns) + u64::from(x))
    }

    pub fn contains(self, tile: Tile) -> bool {
        self.position(tile).is_some()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn levels() {
        let photo = [
            ((268, 357), (1, 1)),
            ((536, 714), (2, 2)),
            ((1071, 1428), (3, 3)),
            ((2142, 2856), (5, 6)),
            ((4284, 5712), (9, 12)),
        ];
        for (size, image, expected) in [
            // The table of the specification.
            (512, (4284, 5712), &photo[..]),
            (512, (512, 512), &[((512, 512), (1, 1))]),
            (512, (1, 1), &[((1, 1), (1, 1))]),
            (512, (513, 1), &[((257, 1), (1, 1)), ((513, 1), (2, 1))]),
            (512, (1024, 7), &[((512, 4), (1, 1)), ((1024, 7), (2, 1))]),
            (
                512,
                (1025, 1024),
                &[
                    ((257, 256), (1, 1)),
                    ((513, 512), (2, 1)),
                    ((1025, 1024), (3, 2)),
                ],
            ),
        ] {
            let tiles = Tiles::new(size, image);
            assert_eq!(tiles.max_zoom() as usize, expected.len() - 1, "{tiles:?}");
            let levels: Vec<_> = (0..=tiles.max_zoom())
                .map(|z| (tiles.level(z), tiles.grid(z)))
                .collect();
            assert_eq!(levels, expected, "{tiles:?}");
        }

        let panorama = Tiles::new(512, (30_000, 5000));
        assert_eq!((panorama.max_zoom(), panorama.level(0)), (6, (469, 79)));
        let largest = Tiles::new(128, (u32::MAX, u32::MAX));
        assert_eq!((largest.max_zoom(), largest.level(0)), (25, (128, 128)));
        assert!(largest.count() > 1 << 50);
    }

    #[test]
    fn positions_follow_the_file() {
        let tiles = Tiles::new(512, (4284, 5712));
        let mut position = 0;
        for z in 0..=4 {
            let (columns, rows) = tiles.grid(z);
            for y in 0..rows {
                for x in 0..columns {
                    assert_eq!(tiles.position(Tile { z, x, y }), Some(position));
                    position += 1;
                }
            }
            for (x, y) in [(columns, 0), (0, rows), (u32::MAX, u32::MAX)] {
                assert!(!tiles.contains(Tile { z, x, y }), "{z} {x} {y}");
            }
        }
        assert_eq!((position, tiles.count()), (152, 152));
        for z in [5, 32, u32::MAX] {
            assert!(!tiles.contains(Tile { z, x: 0, y: 0 }), "{z}");
        }
    }

    #[test]
    fn sizes() {
        for size in [128, 512, 1000, 1024] {
            assert!(check_size(size).is_ok(), "{size}");
        }
        for size in [0, 127, 1025, u32::MAX] {
            assert!(check_size(size).is_err(), "{size}");
        }
    }
}
