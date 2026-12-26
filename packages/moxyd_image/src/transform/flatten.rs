use std::borrow::Cow;

use super::{Fingerprint, Transform};
use crate::{
    error::Result,
    image::{Image, Shape},
    math::{MAX_8, div_round},
};

/// Puts the image on a background, for formats without transparency.
pub struct Flatten(pub [u8; 3]);

impl Transform for Flatten {
    fn output(&self, input: Shape) -> Shape {
        Shape::new(input.width, input.height, false)
    }

    fn apply<'a>(&self, image: Cow<'a, Image>) -> Result<Cow<'a, Image>> {
        if !image.shape().alpha {
            return Ok(image);
        }

        let mut flat = Image::zeroed(self.output(image.shape()));
        let source = image.data().as_chunks::<4>().0;
        for (target, pixel) in flat
            .data_mut()
            .as_chunks_mut::<3>()
            .0
            .iter_mut()
            .zip(source)
        {
            let alpha = u32::from(pixel[3]);
            for ((target, &color), &background) in target.iter_mut().zip(pixel).zip(&self.0) {
                let sum = u32::from(color) * alpha + u32::from(background) * (MAX_8 - alpha);
                *target = div_round(sum, MAX_8) as u8;
            }
        }
        Ok(Cow::Owned(flat))
    }

    fn fingerprint(&self, out: &mut Fingerprint) {
        out.tag("flatten");
        out.bytes(&self.0);
    }
}
