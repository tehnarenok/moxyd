use std::borrow::Cow;

use super::{Fingerprint, Transform};
use crate::{
    error::Result,
    image::{Image, Orientation, Shape},
};

/// Applies the EXIF orientation. Depends on the file, not on settings.
pub struct Orient(pub Orientation);

impl Transform for Orient {
    fn output(&self, input: Shape) -> Shape {
        self.0.apply(input)
    }

    fn apply<'a>(&self, image: Cow<'a, Image>) -> Result<Cow<'a, Image>> {
        Ok(match (self.0.exif(), image.shape().alpha) {
            (1, _) => image,
            (_, false) => orient::<3>(self.0, image),
            (_, true) => orient::<4>(self.0, image),
        })
    }

    fn fingerprint(&self, _out: &mut Fingerprint) {}
}

fn orient<const N: usize>(orientation: Orientation, image: Cow<Image>) -> Cow<Image> {
    if orientation.swaps_sides() {
        return Cow::Owned(turn::<N>(orientation, &image));
    }

    let mut image = image.into_owned();
    let stride = image.shape().stride();
    let pixels = image.data_mut();
    match orientation.exif() {
        2 => pixels
            .chunks_exact_mut(stride)
            .for_each(|row| row.as_chunks_mut::<N>().0.reverse()),
        3 => pixels.as_chunks_mut::<N>().0.reverse(),
        4 => {
            let mut rows = pixels.chunks_exact_mut(stride);
            while let (Some(top), Some(bottom)) = (rows.next(), rows.next_back()) {
                top.swap_with_slice(bottom);
            }
        }
        _ => {}
    }
    Cow::Owned(image)
}

/// Orientations 5 to 8, which exchange rows and columns.
fn turn<const N: usize>(orientation: Orientation, image: &Image) -> Image {
    /// Squares of this size fit into the CPU cache, whole columns do not.
    const BLOCK: usize = 32;

    let (width, height) = (image.shape().width as usize, image.shape().height as usize);
    let mut turned = Image::zeroed(orientation.apply(image.shape()));
    let source = image.data().as_chunks::<N>().0;
    let target = turned.data_mut().as_chunks_mut::<N>().0;

    // Where the row (column) of the result comes from: 5 mirrors nothing,
    // 6 the vertical axis of the source, 8 the horizontal one, 7 both.
    let (mirror_x, mirror_y) = match orientation.exif() {
        5 => (false, false),
        6 => (false, true),
        7 => (true, true),
        _ => (true, false),
    };

    for top in (0..width).step_by(BLOCK) {
        for left in (0..height).step_by(BLOCK) {
            for y in top..(top + BLOCK).min(width) {
                let source_x = if mirror_x { width - 1 - y } else { y };
                for x in left..(left + BLOCK).min(height) {
                    let source_y = if mirror_y { height - 1 - x } else { x };
                    target[y * height + x] = source[source_y * width + source_x];
                }
            }
        }
    }
    turned
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `abc/def`, stored in every orientation. The expected values follow the
    /// definition of the tag: where row 0 and column 0 are.
    #[test]
    fn follows_the_exif_definition() {
        for (exif, expected) in [
            (1, "abc/def"),
            (2, "cba/fed"),
            (3, "fed/cba"),
            (4, "def/abc"),
            (5, "ad/be/cf"),
            (6, "da/eb/fc"),
            (7, "fc/eb/da"),
            (8, "cf/be/ad"),
        ] {
            for alpha in [false, true] {
                let shape = Shape::new(3, 2, alpha);
                let data = b"abcdef"
                    .iter()
                    .flat_map(|&byte| vec![byte; shape.channels()])
                    .collect();
                let image = Image::new(shape, data).unwrap();

                let orient = Orient(Orientation::from_exif(exif));
                let result = orient.apply(Cow::Borrowed(&image)).unwrap();
                assert_eq!(result.shape(), orient.output(shape));

                let rows: Vec<String> = result
                    .data()
                    .chunks(result.shape().stride())
                    .map(|row| {
                        row.chunks(shape.channels())
                            .map(|pixel| char::from(pixel[0]))
                            .collect()
                    })
                    .collect();
                assert_eq!(rows.join("/"), expected, "orientation {exif}");
            }
        }
    }
}
