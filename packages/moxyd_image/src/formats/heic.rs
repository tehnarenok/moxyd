use zune_core::{bytestream::ZCursor, colorspace::ColorSpace, options::DecoderOptions};
use zune_heic::HeifDecoder;

use super::{Decoded, Decoder, Header, Parallel, SourceFormat, common::spread_gray, memory};
use crate::{
    error::{Error, Result},
    image::{Image, Orientation, Shape},
    math::{MAX_8, div_round},
};

/// Brands of HEVC still images. `mif1` alone could also be AVIF.
const BRANDS: [&[u8; 4]; 6] = [b"heic", b"heix", b"heim", b"heis", b"hevc", b"hevx"];

/// Bytes per pixel of an iPhone photo, measured plus 10%.
const DECODE: f64 = 7.0;
/// Bytes per pixel of one coded picture: planes and block information.
const PICTURE: f64 = 3.3;

pub struct Heic;

fn open<'a>(
    data: &'a [u8],
    layout: &Layout,
    threads: usize,
) -> Result<(HeifDecoder<ZCursor<&'a [u8]>>, Shape)> {
    let options = DecoderOptions::default()
        .set_num_threads(u8::try_from(threads).unwrap_or(u8::MAX))
        // Results must be the same everywhere, so not on macOS either.
        .hvec_set_use_videotoolbox(false)
        .set_max_width(layout.width as usize)
        .set_max_height(layout.height as usize)
        .set_hevc_max_mdat_size(data.len());
    let mut decoder = HeifDecoder::new_with_options(ZCursor::new(data), options);
    decoder.decode_headers().map_err(Error::invalid)?;

    let missing = || Error::invalid("the HEIC has no picture");
    let side = |side: Option<usize>| {
        u32::try_from(side.ok_or_else(missing)?)
            .map_err(|_| Error::TooLarge("a side does not fit into 32 bits".into()))
    };
    let alpha = match decoder.colorspace().ok_or_else(missing)? {
        ColorSpace::RGB | ColorSpace::Luma => false,
        ColorSpace::RGBA | ColorSpace::LumaA => true,
        color => return Err(Error::invalid(format!("unexpected pixels: {color:?}"))),
    };
    // Tiles can leave out the size that `Layout` reads. For the image itself the
    // decoder checks it, but not for the plane with the transparency, and the
    // crop hides it from us. No known encoder makes such files.
    if alpha && layout.cropped && layout.tiled {
        return Err(Error::invalid("a cropped HEIC with tiles and transparency"));
    }

    let shape = Shape::new(side(decoder.width())?, side(decoder.height())?, alpha);
    Ok((decoder, shape))
}

impl Decoder for Heic {
    fn format(&self) -> SourceFormat {
        SourceFormat::Heic
    }

    fn matches(&self, head: &[u8]) -> bool {
        let Some((len, rest)) = head.split_first_chunk::<4>() else {
            return false;
        };
        let len = u32::from_be_bytes(*len) as usize;
        let Some(brands) = rest.strip_prefix(b"ftyp") else {
            return false;
        };
        let brands = &brands[..brands.len().min(len.saturating_sub(8))];

        // The second value is the version, never a brand.
        brands
            .as_chunks::<4>()
            .0
            .iter()
            .enumerate()
            .any(|(index, brand)| index != 1 && BRANDS.contains(&brand))
    }

    fn header(&self, data: &[u8]) -> Result<Header> {
        let layout = Layout::read(data)?;
        let (_, shape) = open(data, &layout, 1)?;

        // The result, canvases for turning and cropping, the plane of the
        // transparency, one coded picture and a copy of the file.
        let stored = match layout.cropped {
            true => u64::from(layout.width) * u64::from(layout.height),
            false => shape.pixels(),
        };
        let canvases = match (layout.cropped, layout.turned) {
            (true, _) => 2,
            (false, turned) => u64::from(turned),
        };
        let samples = shape.channels() as u64 * canvases + u64::from(shape.alpha);
        let parts = shape
            .bytes()
            .saturating_add(stored.saturating_mul(samples))
            .saturating_add(memory(layout.picture, PICTURE))
            .saturating_add(data.len() as u64);

        Ok(Header {
            shape,
            // The decoder applies the rotation of the container. EXIF only
            // repeats it.
            orientation: Orientation::NORMAL,
            memory: memory(shape.pixels(), DECODE).max(parts),
        })
    }

    /// Tiles are decoded at the same time, one per thread.
    fn parallel(&self, data: &[u8]) -> Result<Parallel> {
        let layout = Layout::read(data)?;
        Ok(Parallel {
            threads: layout.tiles,
            memory: memory(layout.picture, DECODE),
        })
    }

    fn decode(&self, data: &[u8], threads: usize) -> Result<Decoded> {
        let (mut decoder, shape) = open(data, &Layout::read(data)?, threads)?;

        let mut image = Image::zeroed(shape);
        let size = decoder.output_buffer_size().unwrap_or(0);
        // Gray takes less and is spread out afterwards.
        decoder
            .decode_into(&mut image.data_mut()[..size])
            .map_err(Error::invalid)?;
        if size < image.data().len() {
            spread_gray(image.data_mut(), shape);
        }
        if decoder.is_alpha_premultiplied() {
            divide_by_alpha(image.data_mut());
        }

        Ok(Decoded {
            image,
            orientation: Orientation::NORMAL,
            profile: decoder.icc_data().cloned(),
        })
    }
}

fn divide_by_alpha(rgba: &mut [u8]) {
    for pixel in rgba.as_chunks_mut::<4>().0 {
        let alpha = u32::from(pixel[3]);
        if (1..MAX_8).contains(&alpha) {
            for sample in &mut pixel[..3] {
                *sample = div_round(u32::from(*sample) * MAX_8, alpha).min(MAX_8) as u8;
            }
        }
    }
}

/// Sizes that the decoder trusts and allocates before it reads the data. A
/// failed allocation would end the whole process, so they are checked here.
struct Layout {
    /// Largest sides that the file declares, before turning and cropping. They
    /// can come from different pictures.
    width: u32,
    height: u32,
    /// Pixels of the largest coded picture: the whole image or one tile.
    picture: u64,
    /// Maybe only a thumbnail, like `cropped`.
    turned: bool,
    cropped: bool,
    /// Some image is a grid of coded pictures.
    tiled: bool,
    /// Coded pictures of the image that has the most.
    tiles: usize,
}

impl Layout {
    fn read(data: &[u8]) -> Result<Self> {
        Self::try_read(data)?.ok_or_else(|| Error::invalid("damaged HEIC structure"))
    }

    /// `None` if a size does not fit.
    fn try_read(data: &[u8]) -> Result<Option<Self>> {
        let mut layout = Self {
            width: 0,
            height: 0,
            picture: 0,
            turned: false,
            cropped: false,
            tiled: false,
            tiles: 1,
        };

        for item in Boxes(data) {
            let Some((kind, body)) = item else {
                return Ok(None);
            };
            if kind != b"meta" {
                continue;
            }
            // Version and flags come first.
            for item in Boxes(body.get(4..).unwrap_or_default()) {
                let valid = match item {
                    None => false,
                    Some((b"iloc", body)) => locations_fit(body, data.len() as u64).is_some(),
                    Some((b"iprp", body)) => layout.read_properties(body)?.is_some(),
                    Some((b"iinf", body)) => {
                        layout.tiled = body.windows(4).any(|kind| kind == b"grid");
                        true
                    }
                    Some((b"iref", body)) => {
                        layout.tiles = most_parts(body).max(1);
                        true
                    }
                    Some(_) => true,
                };
                if !valid {
                    return Ok(None);
                }
            }
        }
        Ok(Some(layout))
    }

    fn read_properties(&mut self, iprp: &[u8]) -> Result<Option<()>> {
        for item in Boxes(iprp) {
            match item {
                None => return Ok(None),
                Some((b"ipco", body)) => {
                    for property in Boxes(body) {
                        match property {
                            None => return Ok(None),
                            Some((b"irot", _)) => self.turned = true,
                            Some((b"clap", _)) => self.cropped = true,
                            Some((b"ispe", body)) => {
                                let mut read = Reader(body.get(4..).unwrap_or_default());
                                let (Some(width), Some(height)) = (read.uint(4), read.uint(4))
                                else {
                                    return Ok(None);
                                };
                                self.width = self.width.max(width as u32);
                                self.height = self.height.max(height as u32);
                            }
                            // Uncompressed images need other limits, and no
                            // camera makes them.
                            Some((b"uncC", _)) => return Err(Error::UnsupportedFormat),
                            Some((b"hvcC", body)) => match largest_picture(body) {
                                None => return Ok(None),
                                Some(pixels) => self.picture = self.picture.max(pixels),
                            },
                            Some(_) => {}
                        }
                    }
                }
                Some(_) => {}
            }
        }
        Ok(Some(()))
    }
}

/// Boxes with their type and contents. Yields `None` for one that does not fit
/// into its parent, and ends.
struct Boxes<'a>(&'a [u8]);

impl<'a> Iterator for Boxes<'a> {
    type Item = Option<(&'a [u8; 4], &'a [u8])>;

    fn next(&mut self) -> Option<Self::Item> {
        let data = self.0;
        self.0 = &[];
        let kind = data.get(4..)?.first_chunk()?;

        let mut read = Reader(data);
        let parsed = (|| {
            let len = read.uint(4)?;
            read.uint(4)?;
            let (header, len) = match len {
                0 => (8, data.len() as u64),
                1 => (16, read.uint(8)?),
                len => (8, len),
            };
            let body = data.get(header..usize::try_from(len).ok()?)?;
            Some((body, &data[len as usize..]))
        })();

        Some(parsed.map(|(body, rest)| {
            self.0 = rest;
            (kind, body)
        }))
    }
}

/// Big-endian numbers.
struct Reader<'a>(&'a [u8]);

impl Reader<'_> {
    fn uint(&mut self, len: usize) -> Option<u64> {
        let (bytes, rest) = self.0.split_at_checked(len)?;
        self.0 = rest;
        Some(
            bytes
                .iter()
                .fold(0, |value, &byte| value << 8 | u64::from(byte)),
        )
    }
}

/// `iref`: of how many others an image is made. Only used to choose the number of
/// threads, so what cannot be read does not count.
fn most_parts(iref: &[u8]) -> usize {
    let mut read = Reader(iref);
    // The version is in the first byte, and decides how long the number of an
    // item is.
    let id = match read.uint(4).map(|start| start >> 24) {
        Some(0) => 2,
        _ => 4,
    };
    let parts = Boxes(read.0).flatten().filter_map(|(kind, body)| {
        let mut read = Reader(body);
        read.uint(id)?;
        (kind == b"dimg").then_some(read.uint(2)? as usize)
    });
    parts.max().unwrap_or(0)
}

/// `iloc`: where the items are. Together they may not be much longer than the
/// file, although some can share data.
fn locations_fit(iloc: &[u8], file_len: u64) -> Option<()> {
    let mut read = Reader(iloc);
    let version = read.uint(4)? >> 24;
    let sizes = read.uint(2)?;
    let nibble = |shift: u32| (sizes >> shift & 15) as usize;
    let (offset, length, base) = (nibble(12), nibble(8), nibble(4));
    let index = if version == 0 { 0 } else { nibble(0) };
    if [offset, length, base, index].iter().any(|&size| size > 8) {
        return None;
    }

    let wide = if version < 2 { 2 } else { 4 };
    let mut total = 0u64;
    for _ in 0..read.uint(wide)? {
        read.uint(wide)?;
        if version > 0 {
            read.uint(2)?;
        }
        read.uint(2 + base)?;
        for _ in 0..read.uint(2)? {
            read.uint(index)?;
            read.uint(offset)?;
            total = total.checked_add(read.uint(length)?)?;
        }
    }
    (total <= file_len.saturating_mul(2)).then_some(())
}

/// `hvcC`: the largest picture that its parameter sets describe. ISO/IEC
/// 14496-15, section 8.3.3.1.
fn largest_picture(hvcc: &[u8]) -> Option<u64> {
    /// Version, profile, level and formats, before the parameter sets.
    const FIXED_PART: usize = 22;
    /// The type of a unit has 6 bits.
    const UNIT_TYPE: u64 = 0x3f;
    /// Sequence parameter set.
    const SPS: u64 = 33;

    let mut read = Reader(hvcc.get(FIXED_PART..)?);
    let mut pixels = 0;
    for _ in 0..read.uint(1)? {
        let kind = read.uint(1)? & UNIT_TYPE;
        for _ in 0..read.uint(2)? {
            let len = read.uint(2)? as usize;
            let (unit, rest) = read.0.split_at_checked(len)?;
            read.0 = rest;
            if kind == SPS {
                pixels = pixels.max(picture_size(unit)?);
            }
        }
    }
    Some(pixels)
}

/// Pixels of the picture that a sequence parameter set describes, H.265
/// section 7.3.2.2.
fn picture_size(sps: &[u8]) -> Option<u64> {
    /// Bits of the fields that describe a profile: its number, its
    /// compatibility and its constraints. Section 7.3.3.
    const PROFILE: usize = 88;
    const LEVEL: usize = 8;

    // The unit has a header of 2 bytes, and `00 00 03` stands for `00 00`.
    let mut bytes = Vec::with_capacity(sps.len());
    for &byte in sps.get(2..)? {
        if byte != 3 || !bytes.ends_with(&[0, 0]) {
            bytes.push(byte);
        }
    }

    let mut bits = Bits {
        bytes: &bytes,
        pos: 0,
    };
    // The id of the video parameter set.
    bits.read(4)?;
    let sub_layers = bits.read(3)?;
    // A flag, then the general profile and level.
    bits.skip(1 + PROFILE + LEVEL);
    if sub_layers > 0 {
        // Which of them have a profile and a level of their own. There are
        // always 8 pairs of flags.
        let flags = (0..8)
            .map(|_| Some((bits.read(1)?, bits.read(1)?)))
            .collect::<Option<Vec<_>>>()?;
        for (profile, level) in &flags[..sub_layers as usize] {
            bits.skip(*profile as usize * PROFILE + *level as usize * LEVEL);
        }
    }
    // The id of this set, then the chroma format. 4:4:4 has one more flag.
    bits.exp_golomb()?;
    if bits.exp_golomb()? == 3 {
        bits.skip(1);
    }
    bits.exp_golomb()?.checked_mul(bits.exp_golomb()?)
}

struct Bits<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl Bits<'_> {
    fn skip(&mut self, count: usize) {
        self.pos += count;
    }

    fn read(&mut self, count: usize) -> Option<u64> {
        (0..count).try_fold(0, |value, _| {
            let byte = self.bytes.get(self.pos / 8)?;
            let bit = byte >> (7 - self.pos % 8) & 1;
            self.pos += 1;
            Some(value << 1 | u64::from(bit))
        })
    }

    fn exp_golomb(&mut self) -> Option<u64> {
        let mut zeros = 0;
        while self.read(1)? == 0 {
            zeros += 1;
            if zeros > 32 {
                return None;
            }
        }
        Some((1 << zeros) - 1 + self.read(zeros)?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_tiles_of_an_iphone_photo() {
        let data = include_bytes!("../../testdata/iphone.heic");
        let layout = Layout::read(data).unwrap();

        // The photo has 45 tiles of 640x896 pixels. Another image in the file has
        // more tiles, and the HDR gain map is one picture.
        assert_eq!(layout.picture, 3_064_320);
        assert_eq!((layout.width, layout.height), (5712, 5712));
        assert!(layout.turned && layout.tiled && !layout.cropped);
        assert_eq!(layout.tiles, 48);

        let single = include_bytes!("../../tests/fixtures/small.heic");
        assert_eq!(Heic.parallel(single).unwrap().threads, 1);
    }

    /// The decoder would try to allocate all of it.
    #[test]
    fn rejects_items_longer_than_the_file() {
        let mut data = include_bytes!("../../testdata/iphone.heic").to_vec();
        let iloc = data.windows(4).position(|kind| kind == b"iloc").unwrap();
        // Version, flags, sizes, count; then id, method, reference, base,
        // count, offset of the first item.
        assert_eq!(&data[iloc + 4..iloc + 5], [1]);
        assert_eq!(&data[iloc + 8..iloc + 10], [0x44, 0]);
        let length = iloc + 12 + 2 + 2 + 2 + 2 + 4;
        data[length..length + 4].fill(0xff);

        assert!(matches!(Heic.header(&data), Err(Error::InvalidImage(_))));
    }

    #[test]
    fn divides_by_alpha() {
        let mut pixels = [50, 100, 200, 100, 7, 7, 7, 0, 9, 9, 9, 255];
        divide_by_alpha(&mut pixels);
        assert_eq!(pixels, [128, 255, 255, 100, 7, 7, 7, 0, 9, 9, 9, 255]);
    }
}
