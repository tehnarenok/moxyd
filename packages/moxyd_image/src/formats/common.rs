//! What the formats of the `image` crate have in common.

use image::{ColorType, ImageDecoder, ImageError, Limits, metadata::Orientation as Exif};

use super::{Decoded, is_usable_profile};
use crate::{
    error::{Error, Result},
    image::{Image, Orientation, Shape},
    math::{MAX_8, MAX_16, div_round},
};

pub fn decode_error(err: ImageError) -> Error {
    match err {
        ImageError::Limits(err) => Error::TooLarge(err.to_string()),
        err => Error::invalid(err),
    }
}

/// Shape of the pixels that `decode` returns.
pub fn shape(decoder: &impl ImageDecoder) -> Shape {
    let (width, height) = decoder.dimensions();
    Shape::new(width, height, decoder.color_type().has_alpha())
}

/// Damaged metadata does not make a picture unusable.
pub fn orientation(decoder: &mut impl ImageDecoder) -> Orientation {
    let exif = decoder.exif_metadata().ok().flatten().unwrap_or_default();
    // Some WebP files repeat the JPEG prefix.
    let exif = exif.strip_prefix(b"Exif\0\0").unwrap_or(&exif);

    Exif::from_exif_chunk(exif).map_or(Orientation::NORMAL, |orientation| {
        Orientation::from_exif(orientation.to_exif())
    })
}

/// Decodes and converts to 8-bit RGB or RGBA. `max_memory` limits what the
/// decoder allocates itself, where it supports that.
pub fn decode(mut decoder: impl ImageDecoder, max_memory: u64) -> Result<Decoded> {
    let mut limits = Limits::no_limits();
    limits.max_alloc = Some(max_memory);
    decoder.set_limits(limits).map_err(decode_error)?;

    let shape = shape(&decoder);
    let orientation = orientation(&mut decoder);
    let profile = decoder.icc_profile().ok().flatten();
    let profile = profile.filter(|profile| is_usable_profile(profile.len()));
    let color = decoder.color_type();
    let size = usize::try_from(decoder.total_bytes())
        .map_err(|_| Error::TooLarge("the pixels do not fit into memory".into()))?;

    let data = match color {
        ColorType::Rgb8 | ColorType::Rgba8 => {
            let mut data = vec![0; size];
            decoder.read_image(&mut data).map_err(decode_error)?;
            data
        }
        // Decoded into the beginning of the result and spread out there.
        ColorType::L8 | ColorType::La8 => {
            let mut data = vec![0; shape.bytes() as usize];
            decoder
                .read_image(&mut data[..size])
                .map_err(decode_error)?;
            spread_gray(&mut data, shape);
            data
        }
        ColorType::L16 | ColorType::La16 | ColorType::Rgb16 | ColorType::Rgba16 => {
            let mut wide = vec![0; size];
            decoder.read_image(&mut wide).map_err(decode_error)?;
            narrow(&wide, color.channel_count().into(), shape)
        }
        color => return Err(Error::invalid(format!("unexpected pixels: {color:?}"))),
    };

    Ok(Decoded {
        image: Image::new(shape, data)?,
        orientation,
        profile,
    })
}

/// Turns gray (and alpha) samples at the beginning of `data` into RGB(A) that
/// fills it.
pub fn spread_gray(data: &mut [u8], shape: Shape) {
    let (from, to) = match shape.alpha {
        true => (2, 4),
        false => (1, 3),
    };

    // Backwards, so that no sample is overwritten before it is read.
    for pixel in (0..shape.pixels() as usize).rev() {
        let gray = data[pixel * from];
        let alpha = data[pixel * from + from - 1];
        let target = &mut data[pixel * to..][..to];
        target[..3].fill(gray);
        if shape.alpha {
            target[3] = alpha;
        }
    }
}

pub fn divide_by_alpha(rgba: &mut [u8]) {
    for pixel in rgba.as_chunks_mut::<4>().0 {
        let alpha = u32::from(pixel[3]);
        if (1..MAX_8).contains(&alpha) {
            for sample in &mut pixel[..3] {
                *sample = div_round(u32::from(*sample) * MAX_8, alpha).min(MAX_8) as u8;
            }
        }
    }
}

/// One sample with 16 bits to 8 bits.
pub fn narrow_sample(sample: u16) -> u8 {
    div_round(u32::from(sample) * MAX_8, MAX_16) as u8
}

/// 16-bit samples in native byte order to 8-bit RGB(A).
fn narrow(wide: &[u8], samples: usize, shape: Shape) -> Vec<u8> {
    let mut data = Vec::with_capacity(shape.bytes() as usize);
    let gray = samples < 3;

    for pixel in wide.chunks_exact(samples * 2) {
        let sample = |index: usize| {
            narrow_sample(u16::from_ne_bytes([pixel[index * 2], pixel[index * 2 + 1]]))
        };
        match gray {
            true => data.extend([sample(0); 3]),
            false => data.extend([sample(0), sample(1), sample(2)]),
        }
        if shape.alpha {
            data.push(sample(samples - 1));
        }
    }
    data
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn converts_gray() {
        let mut data = vec![10, 20, 0, 0, 0, 0];
        spread_gray(&mut data, Shape::new(2, 1, false));
        assert_eq!(data, [10, 10, 10, 20, 20, 20]);

        let mut data = vec![10, 11, 20, 21, 0, 0, 0, 0];
        spread_gray(&mut data, Shape::new(2, 1, true));
        assert_eq!(data, [10, 10, 10, 11, 20, 20, 20, 21]);
    }

    #[test]
    fn converts_16_bits() {
        let wide = |samples: &[u16]| {
            samples
                .iter()
                .flat_map(|sample| sample.to_ne_bytes())
                .collect::<Vec<_>>()
        };

        let rgba = wide(&[0, 128, 65535, 257]);
        assert_eq!(narrow(&rgba, 4, Shape::new(1, 1, true)), [0, 0, 255, 1]);
        let gray = wide(&[129, 65406]);
        assert_eq!(narrow(&gray, 2, Shape::new(1, 1, true)), [1, 1, 1, 254]);
    }
}
