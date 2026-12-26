use std::borrow::Cow;

use moxcms::{
    CmsError, ColorProfile, DataColorSpace, Layout, Transform8BitExecutor, TransformOptions,
};
use tracing::warn;

use super::{Fingerprint, Transform};
use crate::{error::Result, image::Image};

/// Converts to sRGB. Depends on the file, not on settings.
///
/// Without a profile the image is taken as sRGB. The same happens if the
/// profile is damaged or does not describe RGB or gray: decoders already turn
/// CMYK into RGB, so its profile no longer applies.
pub struct ToSrgb(pub Option<Vec<u8>>);

/// Pixels converted at once.
const CHUNK: usize = 4096;

impl Transform for ToSrgb {
    fn apply<'a>(&self, image: Cow<'a, Image>) -> Result<Cow<'a, Image>> {
        let Some(profile) = &self.0 else {
            return Ok(image);
        };

        match Conversion::new(profile, image.shape().alpha) {
            Ok(Some(conversion)) => conversion.apply(image),
            Ok(None) => Ok(image),
            Err(err) => {
                warn!("ignoring a color profile: {err}");
                Ok(image)
            }
        }
    }

    fn fingerprint(&self, _out: &mut Fingerprint) {}
}

enum Conversion {
    Rgb(std::sync::Arc<Transform8BitExecutor>),
    Gray(Box<[[u8; 3]; 256]>),
}

impl Conversion {
    /// `None` if there is nothing to convert.
    fn new(profile: &[u8], alpha: bool) -> Result<Option<Self>, CmsError> {
        let profile = ColorProfile::new_from_slice(profile)?;
        let srgb = ColorProfile::new_srgb();
        let options = TransformOptions::default();

        match profile.color_space {
            DataColorSpace::Rgb => {
                let rgb =
                    profile.create_transform_8bit(Layout::Rgb, &srgb, Layout::Rgb, options)?;
                if changes_nothing(rgb.as_ref())? {
                    return Ok(None);
                }
                if !alpha {
                    return Ok(Some(Self::Rgb(rgb)));
                }
                profile
                    .create_transform_8bit(Layout::Rgba, &srgb, Layout::Rgba, options)
                    .map(|rgba| Some(Self::Rgb(rgba)))
            }
            DataColorSpace::Gray => {
                let gray =
                    profile.create_transform_8bit(Layout::Gray, &srgb, Layout::Rgb, options)?;
                let samples: Vec<u8> = (0..=255).collect();
                let mut table = Box::new([[0; 3]; 256]);
                gray.transform(&samples, table.as_flattened_mut())?;
                Ok(Some(Self::Gray(table)))
            }
            _ => Ok(None),
        }
    }

    fn apply(self, image: Cow<Image>) -> Result<Cow<Image>> {
        let channels = image.shape().channels();
        let is_gray = |image: &Image| {
            let mut pixels = image.data().chunks_exact(channels);
            pixels.all(|pixel| pixel[0] == pixel[1] && pixel[1] == pixel[2])
        };
        if matches!(self, Self::Gray(_)) && !is_gray(&image) {
            warn!("ignoring a color profile: gray, but the image has colors");
            return Ok(image);
        }

        let mut image = image.into_owned();
        match self {
            Self::Rgb(transform) => {
                let mut source = vec![0; CHUNK * channels];
                for chunk in image.data_mut().chunks_mut(CHUNK * channels) {
                    let source = &mut source[..chunk.len()];
                    source.copy_from_slice(chunk);
                    transform
                        .transform(source, chunk)
                        .map_err(crate::error::Error::invalid)?;
                }
            }
            Self::Gray(table) => {
                for pixel in image.data_mut().chunks_exact_mut(channels) {
                    let gray = usize::from(pixel[0]);
                    pixel[..3].copy_from_slice(&table[gray]);
                }
            }
        }
        Ok(Cow::Owned(image))
    }
}

/// Most files carry an sRGB profile. Converting would only add rounding
/// errors, so it is skipped if no color moves by more than one step.
fn changes_nothing(transform: &Transform8BitExecutor) -> Result<bool, CmsError> {
    let steps = || (0..=255u8).step_by(17);
    let colors: Vec<u8> = steps()
        .flat_map(|r| steps().flat_map(move |g| steps().flat_map(move |b| [r, g, b])))
        .collect();
    let mut converted = vec![0; colors.len()];
    transform.transform(&colors, &mut converted)?;

    let mut samples = colors.iter().zip(&converted);
    Ok(samples.all(|(before, after)| before.abs_diff(*after) <= 1))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::image::Shape;

    fn convert(profile: ColorProfile, shape: Shape, pixels: &[u8]) -> Vec<u8> {
        let image = Image::new(shape, pixels.to_vec()).unwrap();
        ToSrgb(Some(profile.encode().unwrap()))
            .apply(Cow::Owned(image))
            .unwrap()
            .data()
            .to_vec()
    }

    #[test]
    fn keeps_srgb_exactly() {
        let pixels: Vec<u8> = (0..=254).collect();
        let result = convert(ColorProfile::new_srgb(), Shape::new(85, 1, false), &pixels);
        assert_eq!(result, pixels);
    }

    #[test]
    fn keeps_alpha() {
        let result = convert(
            ColorProfile::new_display_p3(),
            Shape::new(2, 1, true),
            &[200, 100, 50, 7, 0, 0, 0, 0],
        );
        assert_eq!((result[3], result[7]), (7, 0));
        assert!(result[0] > 200, "{result:?}");
    }

    #[test]
    fn converts_gray_but_not_colors() {
        let gamma = || ColorProfile::new_gray_with_gamma(1.0);
        let gray = convert(gamma(), Shape::new(1, 1, false), &[55, 55, 55]);
        // Linear 55 is sRGB 128.
        assert!(
            gray.iter().all(|sample| sample.abs_diff(128) <= 1),
            "{gray:?}"
        );

        let colors = convert(gamma(), Shape::new(1, 1, false), &[55, 56, 55]);
        assert_eq!(colors, [55, 56, 55]);
    }

    #[test]
    fn ignores_a_damaged_profile() {
        let image = Image::new(Shape::new(1, 1, false), vec![1, 2, 3]).unwrap();
        let result = ToSrgb(Some(b"not a profile".to_vec()))
            .apply(Cow::Borrowed(&image))
            .unwrap();
        assert_eq!(*result, image);
    }
}
