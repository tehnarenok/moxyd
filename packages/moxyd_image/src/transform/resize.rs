use std::borrow::Cow;

use fast_image_resize::{
    FilterType, PixelType, ResizeAlg, ResizeOptions, Resizer,
    images::{Image as Target, ImageRef},
};

use super::{Fingerprint, Transform};
use crate::{
    config::{self, Fit, Position},
    error::{BoxError, Error, Result},
    image::{Image, Shape},
};

/// Crops and scales with Lanczos3. `pad` only fits the image into the box
/// here, the margins are added by `Pad`.
pub struct Resize {
    pub target: config::Target,
    pub fit: Fit,
    pub position: Position,
    pub enlarge: bool,
}

/// Part of the source, in pixels.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Crop {
    left: f64,
    top: f64,
    width: f64,
    height: f64,
}

impl Resize {
    fn output_size(&self, (width, height): (u32, u32)) -> (u32, u32) {
        match self.target {
            config::Target::Width(side) => {
                let side = self.limit(side, width);
                (side, config::scale(side, height, width))
            }
            config::Target::Height(side) => {
                let side = self.limit(side, height);
                (config::scale(side, width, height), side)
            }
            config::Target::Box {
                width: box_width,
                height: box_height,
            } => {
                // Wider than the box, compared as fractions.
                let is_wider = u64::from(width) * u64::from(box_height)
                    > u64::from(height) * u64::from(box_width);
                if self.fit == Fit::Cover {
                    // The side of which nothing is cropped decides.
                    return if is_wider {
                        let side = self.limit(box_height, height);
                        (config::scale(side, box_width, box_height), side)
                    } else {
                        let side = self.limit(box_width, width);
                        (side, config::scale(side, box_height, box_width))
                    };
                }
                if is_wider {
                    let side = self.limit(box_width, width);
                    (side, config::scale(side, height, width))
                } else {
                    let side = self.limit(box_height, height);
                    (config::scale(side, width, height), side)
                }
            }
        }
    }

    fn limit(&self, side: u32, source: u32) -> u32 {
        if self.enlarge { side } else { side.min(source) }
    }

    fn crop(&self, source: Shape, output: Shape) -> Crop {
        let (width, height) = (f64::from(source.width), f64::from(source.height));
        let boxed = matches!(self.target, config::Target::Box { .. });
        if !boxed || self.fit != Fit::Cover {
            return Crop {
                left: 0.0,
                top: 0.0,
                width,
                height,
            };
        }

        let (output_width, output_height) = (f64::from(output.width), f64::from(output.height));
        let scale = (output_width / width).max(output_height / height);
        let (crop_width, crop_height) = (
            (output_width / scale).min(width),
            (output_height / scale).min(height),
        );
        let (x, y) = self.position.halves();
        let mut left = (width - crop_width) * f64::from(x) / 2.0;
        let mut top = (height - crop_height) * f64::from(y) / 2.0;
        if scale == 1.0 {
            // Without scaling, half a pixel would only blur the image.
            (left, top) = (left.floor(), top.floor());
        }
        Crop {
            left,
            top,
            width: crop_width,
            height: crop_height,
        }
    }
}

impl Transform for Resize {
    fn output(&self, input: Shape) -> Shape {
        let (width, height) = self.output_size(input.size());
        Shape::new(width, height, input.alpha)
    }

    fn apply<'a>(&self, image: Cow<'a, Image>) -> Result<Cow<'a, Image>> {
        let output = self.output(image.shape());
        if output == image.shape() {
            return Ok(image);
        }
        let crop = self.crop(image.shape(), output);
        resize(&image, crop, output)
            .map(Cow::Owned)
            .map_err(Error::Encode)
    }

    fn fingerprint(&self, out: &mut Fingerprint) {
        out.tag("resize");
        match self.target {
            config::Target::Width(side) => {
                out.bytes(b"w");
                out.number(side);
            }
            config::Target::Height(side) => {
                out.bytes(b"h");
                out.number(side);
            }
            config::Target::Box { width, height } => {
                // The position of `pad` belongs to the margins.
                match self.fit {
                    Fit::Cover => {
                        let (x, y) = self.position.halves();
                        out.bytes(&[b'c', x, y]);
                    }
                    Fit::Pad | Fit::Inside => out.bytes(b"i"),
                }
                out.number(width);
                out.number(height);
            }
        }
        out.bytes(&[self.enlarge.into()]);
    }
}

/// Works on horizontal strips of the result. In one piece the resizer would
/// need a second copy of a source with alpha, and an intermediate image as
/// wide as the source and as high as the result.
fn resize(image: &Image, crop: Crop, output: Shape) -> Result<Image, BoxError> {
    /// Bytes of a strip in the intermediate image, or in the copy of the
    /// source.
    const STRIP: usize = 1 << 20;
    /// Neighbouring strips of the source overlap by the reach of the filter,
    /// so very thin ones waste time.
    const MIN_ROWS: usize = 8;
    /// Lanczos3 looks this far, in pixels of the smaller image.
    const REACH: f64 = 3.0;

    let source = image.shape();
    let pixel_type = match source.alpha {
        true => PixelType::U8x4,
        false => PixelType::U8x3,
    };
    let scale = crop.height / f64::from(output.height);
    let reach = REACH * scale.max(1.0) + 1.0;
    // The copy has as many rows as the strip covers in the source.
    let copied = if source.alpha { scale.max(1.0) } else { 1.0 };
    let rows = ((STRIP / source.stride()) as f64 / copied) as usize;
    let rows = rows.max(MIN_ROWS);

    let options = ResizeOptions::new().resize_alg(ResizeAlg::Convolution(FilterType::Lanczos3));
    let mut resizer = Resizer::new();
    let mut result = Image::zeroed(output);

    for (index, strip) in result
        .data_mut()
        .chunks_mut(rows * output.stride())
        .enumerate()
    {
        let height = strip.len() / output.stride();
        let top = crop.top + (index * rows) as f64 * scale;
        let bottom = top + height as f64 * scale;

        // Every row of the source that the filter can touch.
        let first = (top - reach).floor().max(0.0) as u32;
        let last = ((bottom + reach).ceil() as u32).min(source.height);
        let range = first as usize * source.stride()..last as usize * source.stride();

        let view = ImageRef::new(source.width, last - first, &image.data()[range], pixel_type)?;
        let mut target = Target::from_slice_u8(output.width, height as u32, strip, pixel_type)?;
        let top = top - f64::from(first);
        let crop_height = (height as f64 * scale).min(f64::from(last - first) - top);
        resizer.resize(
            &view,
            &mut target,
            &options.crop(crop.left, top, crop.width, crop_height),
        )?;
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Strips must not be visible: a one-piece resize gives the same pixels.
    #[test]
    fn strips_match_one_piece() {
        for alpha in [false, true] {
            // Wide, so that strips are thin.
            let source = Shape::new(5000, 700, alpha);
            let mut seed = 1u32;
            let noise = (0..source.bytes())
                .map(|index| {
                    seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
                    ((seed >> 25) as u8).wrapping_add((index / 40_000) as u8)
                })
                .collect();
            let image = Image::new(source, noise).unwrap();

            for (width, height) in [(1111, 333), (90, 500), (5000, 350), (5200, 900)] {
                let output = Shape::new(width, height, alpha);
                let crop = Crop {
                    left: 0.0,
                    top: 10.3,
                    width: 5000.0,
                    height: 680.5,
                };
                let strips = resize(&image, crop, output).unwrap();

                let kind = if alpha {
                    PixelType::U8x4
                } else {
                    PixelType::U8x3
                };
                let view = ImageRef::new(5000, 700, image.data(), kind).unwrap();
                let mut whole = Target::new(width, height, kind);
                let options = ResizeOptions::new()
                    .resize_alg(ResizeAlg::Convolution(FilterType::Lanczos3))
                    .crop(crop.left, crop.top, crop.width, crop.height);
                Resizer::new().resize(&view, &mut whole, &options).unwrap();

                let difference = strips
                    .data()
                    .iter()
                    .zip(whole.buffer())
                    .map(|(a, b)| a.abs_diff(*b))
                    .max();
                assert!(difference <= Some(1), "{width}x{height}: {difference:?}");
            }
        }
    }
}
