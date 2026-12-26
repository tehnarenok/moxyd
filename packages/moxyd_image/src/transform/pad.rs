use std::borrow::Cow;

use super::{Fingerprint, Transform};
use crate::{
    config::{Background, Position},
    error::{Error, Result},
    image::{Image, Shape},
};

/// Adds margins up to an exact size.
pub struct Pad {
    pub width: u32,
    pub height: u32,
    pub position: Position,
    pub background: Background,
}

impl Transform for Pad {
    fn output(&self, input: Shape) -> Shape {
        if input.size() == (self.width, self.height) {
            return input;
        }
        let alpha = input.alpha || self.background == Background::Transparent;
        Shape::new(self.width, self.height, alpha)
    }

    fn apply<'a>(&self, image: Cow<'a, Image>) -> Result<Cow<'a, Image>> {
        let (input, output) = (image.shape(), self.output(image.shape()));
        if input == output {
            return Ok(image);
        }
        let (Some(free_x), Some(free_y)) = (
            output.width.checked_sub(input.width),
            output.height.checked_sub(input.height),
        ) else {
            return Err(Error::Encode("the image is larger than its box".into()));
        };

        let mut padded = Image::zeroed(output);
        if let Background::Color([r, g, b]) = self.background {
            let pixel = [r, g, b, 255];
            for target in padded.data_mut().chunks_exact_mut(output.channels()) {
                target.copy_from_slice(&pixel[..output.channels()]);
            }
        }

        let (x, y) = self.position.halves();
        let left = (u64::from(free_x) * u64::from(x) / 2) as usize * output.channels();
        let top = (u64::from(free_y) * u64::from(y) / 2) as usize;
        let width = input.width as usize * output.channels();

        let rows = padded.data_mut().chunks_exact_mut(output.stride());
        let source = image.data().chunks_exact(input.stride());
        for (row, source) in rows.skip(top).zip(source) {
            let row = &mut row[left..left + width];
            if input.alpha == output.alpha {
                row.copy_from_slice(source);
            } else {
                let targets = row.as_chunks_mut::<4>().0;
                for (target, pixel) in targets.iter_mut().zip(source.as_chunks::<3>().0) {
                    target[..3].copy_from_slice(pixel);
                    target[3] = 255;
                }
            }
        }
        Ok(Cow::Owned(padded))
    }

    fn fingerprint(&self, out: &mut Fingerprint) {
        let (x, y) = self.position.halves();
        out.tag("pad");
        out.number(self.width);
        out.number(self.height);
        out.bytes(&[x, y]);
        match self.background {
            Background::Color(color) => {
                out.bytes(b"c");
                out.bytes(&color);
            }
            Background::Transparent => out.bytes(b"t"),
        }
    }
}
