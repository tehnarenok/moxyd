use crate::error::{Error, Result};

/// Size of an image, and whether its pixels are RGBA instead of RGB.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Shape {
    pub width: u32,
    pub height: u32,
    pub alpha: bool,
}

impl Shape {
    pub fn new(width: u32, height: u32, alpha: bool) -> Self {
        Self {
            width,
            height,
            alpha,
        }
    }

    pub fn pixels(self) -> u64 {
        u64::from(self.width) * u64::from(self.height)
    }

    /// Bytes per pixel.
    pub fn channels(self) -> usize {
        if self.alpha { 4 } else { 3 }
    }

    /// Memory of the pixels.
    pub fn bytes(self) -> u64 {
        // The size can come from a damaged file and not be checked yet.
        self.pixels().saturating_mul(self.channels() as u64)
    }

    /// Bytes in one row.
    pub fn stride(self) -> usize {
        self.width as usize * self.channels()
    }

    pub fn size(self) -> (u32, u32) {
        (self.width, self.height)
    }
}

/// 8-bit RGB or RGBA pixels, row by row without gaps. Alpha is straight, not
/// premultiplied.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Image {
    shape: Shape,
    data: Vec<u8>,
}

impl Image {
    pub fn new(shape: Shape, data: Vec<u8>) -> Result<Self> {
        if shape.pixels() == 0 || data.len() as u64 != shape.bytes() {
            return Err(Error::invalid(
                "size of the pixels does not match the image",
            ));
        }
        Ok(Self { shape, data })
    }

    /// Black, or fully transparent.
    pub fn zeroed(shape: Shape) -> Self {
        Self {
            shape,
            data: vec![0; shape.bytes() as usize],
        }
    }

    pub fn shape(&self) -> Shape {
        self.shape
    }

    pub fn data(&self) -> &[u8] {
        &self.data
    }

    pub fn data_mut(&mut self) -> &mut [u8] {
        &mut self.data
    }

    /// Memory that the image holds. Can be more than its pixels need.
    pub fn memory(&self) -> u64 {
        self.data.capacity() as u64
    }

    /// Keeps only the first bytes, as a smaller image in the same memory.
    pub fn crop_memory(&mut self, shape: Shape) {
        debug_assert!(shape.alpha == self.shape.alpha && shape.bytes() <= self.shape.bytes());
        self.data.truncate(shape.bytes() as usize);
        self.shape = shape;
    }

    /// Turns RGBA without a transparent pixel into RGB, in the same memory.
    pub fn drop_unused_alpha(&mut self) {
        let pixels = self.data.as_chunks::<4>().0;
        if !self.shape.alpha || pixels.iter().any(|pixel| pixel[3] != 255) {
            return;
        }

        let count = pixels.len();
        for index in 1..count {
            self.data.copy_within(index * 4..index * 4 + 3, index * 3);
        }
        self.data.truncate(count * 3);
        self.shape.alpha = false;
    }
}

/// How a stored picture has to be turned, as in the EXIF tag: 1 to 8.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Orientation(u8);

impl Orientation {
    pub const NORMAL: Self = Self(1);

    /// Values that EXIF does not define count as normal.
    pub fn from_exif(value: u8) -> Self {
        match value {
            1..=8 => Self(value),
            _ => Self::NORMAL,
        }
    }

    pub fn exif(self) -> u8 {
        self.0
    }

    /// Turned by 90 degrees, so that width and height change places.
    pub fn swaps_sides(self) -> bool {
        self.0 >= 5
    }

    pub fn apply(self, shape: Shape) -> Shape {
        match self.swaps_sides() {
            true => Shape::new(shape.height, shape.width, shape.alpha),
            false => shape,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn drops_only_unused_alpha() {
        let shape = Shape::new(3, 1, true);
        let opaque = vec![1, 2, 3, 255, 4, 5, 6, 255, 7, 8, 9, 255];

        let mut image = Image::new(shape, opaque.clone()).unwrap();
        image.drop_unused_alpha();
        let expected = Image::new(Shape::new(3, 1, false), (1..=9).collect()).unwrap();
        assert_eq!(image, expected);
        assert_eq!(image.memory(), 12);
        image.drop_unused_alpha();
        assert_eq!(image, expected);

        let mut data = opaque;
        data[11] = 254;
        let mut image = Image::new(shape, data).unwrap();
        let before = image.clone();
        image.drop_unused_alpha();
        assert_eq!(image, before);
    }
}
