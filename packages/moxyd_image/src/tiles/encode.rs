//! Cuts, halves and encodes.

use std::{
    borrow::Cow,
    sync::{
        Mutex, PoisonError,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    thread,
};

use super::{TileIndex, Tiles};
use crate::{
    error::Result,
    formats::{Encoder, Parallel},
    image::{Image, Shape},
    math::div_round,
    processor::guard,
    transform::{Flatten, Transform},
};

/// How one tile becomes a file.
#[derive(Clone, Copy)]
pub struct Encoding<'a> {
    pub flatten: Option<&'a Flatten>,
    pub encoder: &'static dyn Encoder,
    pub quality: Option<u8>,
}

impl Encoding<'_> {
    /// What the encoder gets.
    fn input(self, shape: Shape) -> Shape {
        match self.flatten {
            Some(flatten) => flatten.output(shape),
            None => shape,
        }
    }

    fn encode(self, tile: Image) -> Result<Vec<u8>> {
        let mut tile = Cow::Owned(tile);
        if let Some(flatten) = self.flatten {
            tile = flatten.apply(tile)?;
        }
        let mut bytes = self.encoder.encode(&tile, self.quality, 1)?;
        // All of them stay in memory.
        bytes.shrink_to_fit();
        Ok(bytes)
    }

    /// Peak memory of one tile.
    fn tile_memory(self, size: u32, image: Shape) -> u64 {
        let tile = Shape::new(size.min(image.width), size.min(image.height), image.alpha);
        let input = self.input(tile);
        let flat = if input == tile { 0 } else { input.bytes() };
        tile.bytes() + flat + self.encoder.memory(input, self.quality)
    }

    /// Peak memory of `encode`, without the image itself and the result.
    pub fn memory(self, size: u32, image: Shape) -> u64 {
        // The largest level is the image itself, all others are made in the
        // memory of the second one.
        half(image).bytes() + self.tile_memory(size, image)
    }

    /// Estimated size of all tiles together.
    pub fn result(self, image: Shape) -> u64 {
        /// The index and rounding.
        const OVERHEAD: u64 = 16 << 10;

        self.encoder.result(self.input(image), self.quality) / 3 * 4 + OVERHEAD
    }

    pub fn parallel(self, size: u32, image: Shape) -> Parallel {
        let tiles = u64::from(image.width.div_ceil(size)) * u64::from(image.height.div_ceil(size));
        Parallel {
            threads: usize::try_from(tiles).unwrap_or(usize::MAX),
            memory: self.tile_memory(size, image),
        }
    }
}

/// The whole file: the index, then one piece for every tile. It is not put
/// together, that would need its size twice.
pub fn encode(
    size: u32,
    image: &Image,
    encoding: Encoding,
    threads: usize,
) -> Result<Vec<Vec<u8>>> {
    let tiles = Tiles::new(size, image.shape().size());
    let mut levels = Vec::new();
    let mut image = Cow::Borrowed(image);
    loop {
        levels.push(level(size, &image, encoding, threads)?);
        if levels.len() > tiles.max_zoom() as usize {
            break;
        }
        image = Cow::Owned(halve(image));
    }

    // The smallest level comes first.
    let mut pieces = vec![vec![]];
    pieces.extend(levels.into_iter().rev().flatten());
    let sizes = pieces[1..].iter().map(Vec::len);
    pieces[0] = TileIndex::new(encoding.encoder.format(), tiles, sizes)?.write();
    Ok(pieces)
}

/// The tiles of one level, row by row.
fn level(size: u32, image: &Image, encoding: Encoding, threads: usize) -> Result<Vec<Vec<u8>>> {
    let (width, height) = image.shape().size();
    let places: Vec<_> = (0..height)
        .step_by(size as usize)
        .flat_map(|top| {
            (0..width)
                .step_by(size as usize)
                .map(move |left| (left, top))
        })
        .collect();

    // Whoever is done takes the next one.
    let next = AtomicUsize::new(0);
    let failed = AtomicBool::new(false);
    let results: Vec<_> = places.iter().map(|_| Mutex::new(None)).collect();
    let work = || {
        while !failed.load(Ordering::Relaxed) {
            let index = next.fetch_add(1, Ordering::Relaxed);
            let Some(&(left, top)) = places.get(index) else {
                return;
            };
            let result = guard(|| encoding.encode(cut(image, left, top, size)?));
            failed.fetch_or(result.is_err(), Ordering::Relaxed);
            *results[index]
                .lock()
                .unwrap_or_else(PoisonError::into_inner) = Some(result);
        }
    };
    thread::scope(|scope| {
        for _ in 1..threads.min(places.len()) {
            // If there is no thread, the others do its part.
            let _ = thread::Builder::new().spawn_scoped(scope, work);
        }
        work();
    });

    let results = results
        .into_iter()
        .map(|result| result.into_inner().unwrap_or_else(PoisonError::into_inner));
    // After an error some are missing, but the error itself is there.
    results.flatten().collect()
}

fn cut(image: &Image, left: u32, top: u32, size: u32) -> Result<Image> {
    let shape = image.shape();
    let tile = Shape::new(
        size.min(shape.width - left),
        size.min(shape.height - top),
        shape.alpha,
    );
    let mut data = Vec::with_capacity(tile.bytes() as usize);
    let start = left as usize * shape.channels();
    let rows = image.data().chunks_exact(shape.stride());
    for row in rows.skip(top as usize).take(tile.height as usize) {
        data.extend_from_slice(&row[start..][..tile.stride()]);
    }
    Image::new(tile, data)
}

/// Sides are rounded up.
fn half(shape: Shape) -> Shape {
    Shape::new(
        shape.width.div_ceil(2),
        shape.height.div_ceil(2),
        shape.alpha,
    )
}

/// Every pixel is the average of 2×2. At an odd edge there are only two of them,
/// or one. An image that is not borrowed is changed in its own memory.
fn halve(image: Cow<Image>) -> Image {
    let source = image.shape();
    let target = half(source);
    let average = match source.alpha {
        true => average_rows::<4>,
        false => average_rows::<3>,
    };
    let (from, to) = (source.stride(), target.stride());
    // The last row again, if there is no other.
    let rows = |y: usize| (2 * y, (2 * y + 1).min(source.height as usize - 1));

    match image {
        Cow::Borrowed(image) => {
            let mut result = Image::zeroed(target);
            for (y, row) in result.data_mut().chunks_exact_mut(to).enumerate() {
                let (top, bottom) = rows(y);
                average(
                    &image.data()[top * from..][..from],
                    &image.data()[bottom * from..][..from],
                    row,
                );
            }
            result
        }
        Cow::Owned(mut image) => {
            // A result never ends behind the rows that it is made of.
            let mut both = vec![0; 2 * from];
            for y in 0..target.height as usize {
                let (top, bottom) = rows(y);
                let data = image.data_mut();
                both[..from].copy_from_slice(&data[top * from..][..from]);
                both[from..].copy_from_slice(&data[bottom * from..][..from]);
                let (top, bottom) = both.split_at(from);
                average(top, bottom, &mut data[y * to..][..to]);
            }
            image.crop_memory(target);
            image
        }
    }
}

fn average_rows<const CHANNELS: usize>(top: &[u8], bottom: &[u8], target: &mut [u8]) {
    let top = top.as_chunks::<CHANNELS>().0;
    let bottom = bottom.as_chunks::<CHANNELS>().0;
    let target = target.as_chunks_mut::<CHANNELS>().0;

    let pairs = top.chunks(2).zip(bottom.chunks(2));
    for (target, (top, bottom)) in target.iter_mut().zip(pairs) {
        // The last pixel again, if there is no other.
        *target = average([
            top[0],
            top[top.len() - 1],
            bottom[0],
            bottom[bottom.len() - 1],
        ]);
    }
}

fn average<const CHANNELS: usize>(pixels: [[u8; CHANNELS]; 4]) -> [u8; CHANNELS] {
    let sum = |channel: usize| pixels.iter().map(|pixel| u32::from(pixel[channel])).sum();
    if CHANNELS < 4 {
        return std::array::from_fn(|channel| div_round::<u32>(sum(channel), 4) as u8);
    }

    // The colour of transparent pixels must not be seen.
    let alpha: u32 = sum(3);
    std::array::from_fn(|channel| match (channel, alpha) {
        (3, _) => div_round(alpha, 4) as u8,
        (_, 0) => 0,
        _ => {
            let weighted = pixels
                .iter()
                .map(|pixel| u32::from(pixel[channel]) * u32::from(pixel[3]));
            div_round(weighted.sum::<u32>(), alpha) as u8
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn halving() {
        // Sides, alpha, pixels, and what comes out.
        for (width, height, alpha, pixels, expected) in [
            (1, 1, false, &[1, 2, 3][..], &[1, 2, 3][..]),
            (
                2,
                2,
                false,
                &[0, 1, 2, 4, 5, 6, 8, 9, 10, 12, 13, 15],
                &[6, 7, 8],
            ),
            // The last column and the last row have no neighbours.
            (
                3,
                1,
                false,
                &[10, 10, 10, 20, 20, 20, 7, 8, 9],
                &[15, 15, 15, 7, 8, 9],
            ),
            (1, 2, true, &[200, 0, 0, 255, 9, 9, 9, 0], &[200, 0, 0, 128]),
            (1, 2, true, &[200, 1, 2, 0, 9, 9, 9, 0], &[0, 0, 0, 0]),
        ] {
            let image = Image::new(Shape::new(width, height, alpha), pixels.to_vec()).unwrap();
            let result = halve(Cow::Borrowed(&image));
            assert_eq!(result.shape(), half(image.shape()));
            assert_eq!(result.data(), expected);
        }
    }

    #[test]
    fn halving_in_place_is_the_same() {
        for (width, height, alpha) in [(7, 5, false), (8, 6, true), (1, 9, true), (9, 1, false)] {
            let shape = Shape::new(width, height, alpha);
            let data = (0..shape.bytes()).map(|index| (index * 37 % 251) as u8);
            let mut copied = Image::new(shape, data.collect()).unwrap();
            let mut in_place = copied.clone();
            let memory = in_place.memory();
            for _ in 0..4 {
                copied = halve(Cow::Borrowed(&copied));
                in_place = halve(Cow::Owned(in_place));
                assert_eq!(copied, in_place);
                assert_eq!(in_place.memory(), memory);
            }
            assert_eq!(copied.shape().size(), (1, 1));
        }
    }
}
