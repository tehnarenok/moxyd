//! The description of the picture is read here and not by the crate `tiff`: in an
//! upload, only parts of the file are in memory, and everything that a file
//! declares has to be checked before something is allocated for it.

use std::{io::Cursor, ops::Range};

use tiff::{
    TiffError,
    decoder::{Decoder as Reader, DecodingResult, Limits},
};
use zune_core::{bytestream::ZCursor, colorspace::ColorSpace, options::DecoderOptions};
use zune_jpeg::JpegDecoder;

use super::{
    Decoded, Decoder, Header, MAX_PROFILE, SourceFormat,
    common::{divide_by_alpha, narrow_sample, spread_gray},
    is_usable_profile, jpeg, memory,
};
use crate::{
    error::{Error, Result},
    image::{Image, Orientation, Shape},
    math::{MAX_8, div_round},
};

/// Bytes for every strip or tile: where it is and how long, while the crate reads
/// these lists.
const CHUNK: u64 = 80;
/// What a strip with JPEG needs besides its pixels, in bytes per sample.
const JPEG: f64 = 0.1;
/// A strip with JPEG can be this much larger than its pixels.
const JPEG_OVERHEAD: u64 = 64 << 10;

/// Real files have about 20. A directory is always smaller than one part of a
/// file, see `probe_parts`.
const MAX_ENTRIES: u64 = 3000;
/// More samples per pixel are measurements and not a picture.
const MAX_SAMPLES: usize = 16;

pub struct Tiff;

impl Decoder for Tiff {
    fn format(&self) -> SourceFormat {
        SourceFormat::Tiff
    }

    /// Both byte orders, each with the usual and the big kind.
    fn matches(&self, head: &[u8]) -> bool {
        let is_tiff = [b"II*\0", b"MM\0*", b"II+\0", b"MM\0+"]
            .iter()
            .any(|signature| head.starts_with(*signature));
        // A raw photo of a Canon camera.
        is_tiff && head.get(8..10) != Some(b"CR")
    }

    fn header(&self, data: &[u8]) -> Result<Header> {
        Ok(Layout::of_file(data)?.header())
    }

    fn decode(&self, data: &[u8], _threads: usize) -> Result<Decoded> {
        let layout = Layout::of_file(data)?;
        let mut image = Image::zeroed(layout.shape());
        match layout.is_direct() {
            true => decode_direct(data, &layout, &mut image)?,
            false => decode_buffered(data, &layout, &mut image)?,
        }
        if layout.premultiplied {
            divide_by_alpha(image.data_mut());
        }

        Ok(Decoded {
            image,
            orientation: layout.orientation,
            profile: layout.profile(data),
        })
    }
}

type FileReader<'a> = Reader<Cursor<&'a [u8]>>;

fn open<'a>(data: &'a [u8], layout: &Layout) -> Result<FileReader<'a>> {
    let mut limits = Limits::default();
    limits.decoding_buffer_size = usize::try_from(layout.memory()).unwrap_or(usize::MAX);
    limits.intermediate_buffer_size = data.len();
    let reader = Reader::new(Cursor::new(data)).map_err(tiff_error)?;
    Ok(reader.with_limits(limits))
}

fn tiff_error(err: TiffError) -> Error {
    match err {
        TiffError::UnsupportedError(_) => Error::UnsupportedFormat,
        TiffError::LimitsExceeded | TiffError::IntSizeError => Error::TooLarge(err.to_string()),
        err => Error::invalid(err),
    }
}

/// Every strip right to its place in the image.
fn decode_direct(data: &[u8], layout: &Layout, image: &mut Image) -> Result<()> {
    let mut reader = open(data, layout)?;
    let shape = image.shape();
    let strips = image
        .data_mut()
        .chunks_mut(shape.stride() * layout.chunk.1 as usize);

    for (index, strip) in (0..).zip(strips) {
        let height = (strip.len() / shape.stride()) as u32;
        let shape = Shape::new(shape.width, height, shape.alpha);
        let size = shape.pixels() as usize * layout.delivered;
        reader
            .read_chunk_bytes(index, &mut strip[..size])
            .map_err(tiff_error)?;
        if layout.color == Color::Gray {
            spread_gray(strip, shape);
        }
    }
    Ok(())
}

/// Every strip or tile through a buffer, where it becomes 8-bit samples.
fn decode_buffered(data: &[u8], layout: &Layout, image: &mut Image) -> Result<()> {
    let mut chunks = Chunks::new(data, layout)?;
    let samples = layout.pixel_samples();
    let (width, height) = layout.largest_part();
    let mut joined = match layout.planar {
        true => vec![0; width as usize * height as usize * samples],
        false => vec![],
    };

    let mut row = vec![0; width as usize * layout.delivered];

    let shape = image.shape();
    let per_plane = layout.chunks_per_plane();
    for chunk in 0..per_plane {
        let (width, height) = layout.size_of(chunk);
        let (width, height) = (width as usize, height as usize);
        let row = &mut row[..width * layout.delivered];
        if layout.planar {
            let planes = (chunk..).step_by(per_plane as usize);
            for (sample, plane) in (0..samples).zip(planes) {
                chunks.read(plane)?;
                let targets = joined.chunks_exact_mut(width * samples);
                for (y, to) in targets.take(height).enumerate() {
                    chunks.row(y, row);
                    let to = to[sample..].iter_mut().step_by(samples);
                    to.zip(&*row).for_each(|(to, from)| *to = *from);
                }
            }
        } else {
            chunks.read(chunk)?;
        }

        let left = (chunk % layout.across()) as usize * layout.chunk.0 as usize;
        let top = (chunk / layout.across()) as usize * layout.chunk.1 as usize;
        for y in 0..height {
            let from = match layout.planar {
                true => &joined[y * width * samples..][..width * samples],
                false => {
                    chunks.row(y, row);
                    &*row
                }
            };
            let start = (top + y) * shape.stride() + left * shape.channels();
            let to = &mut image.data_mut()[start..][..width * shape.channels()];
            layout.convert(from, to, shape);
        }
    }
    Ok(())
}

/// Reads strips and tiles one after the other. A tile can be larger than its part
/// of the image, but not smaller.
struct Chunks<'a> {
    data: &'a [u8],
    layout: &'a Layout,
    codec: Codec<'a>,
    buffer: DecodingResult,
    /// Samples in a row of `buffer`.
    stride: usize,
}

enum Codec<'a> {
    Plain(Box<FileReader<'a>>),
    /// Not with the crate `tiff`: it has no colour conversion, copies every strip
    /// twice, and refuses pictures that are wider than 16384 pixels.
    Jpeg {
        tables: Option<&'a [u8]>,
    },
}

impl<'a> Chunks<'a> {
    fn new(data: &'a [u8], layout: &'a Layout) -> Result<Self> {
        let codec = match layout.jpeg {
            true => Codec::Jpeg {
                tables: layout.tables(data)?,
            },
            false => Codec::Plain(Box::new(open(data, layout)?)),
        };
        Ok(Self {
            data,
            layout,
            codec,
            buffer: DecodingResult::U8(vec![]),
            stride: layout.chunk.0 as usize * layout.delivered,
        })
    }

    fn read(&mut self, chunk: u32) -> Result<()> {
        // Before the next one is allocated.
        self.buffer = DecodingResult::U8(vec![]);
        match &mut self.codec {
            // With whole rows of a tile, the crate reads all of it at once. With
            // parts of them, some files with LZW end too early for it.
            Codec::Plain(reader) => {
                let bytes = usize::from(self.layout.bits / 8);
                reader
                    .read_chunk_to_buffer(&mut self.buffer, chunk, self.stride * bytes)
                    .map_err(tiff_error)
            }
            Codec::Jpeg { tables } => {
                let strip = self.layout.strip(self.data, chunk)?;
                let mut samples = vec![0; self.layout.stored_bytes() as usize];
                let (width, height) = decode_jpeg(strip, *tables, self.layout, &mut samples)?;
                let size = self.layout.size_of(chunk);
                if width < size.0 || height < size.1 {
                    return Err(Error::invalid("a JPEG in the TIFF is too small"));
                }
                if self.layout.inverted {
                    samples.iter_mut().for_each(|sample| *sample = !*sample);
                }
                self.stride = width as usize * self.layout.delivered;
                self.buffer = DecodingResult::U8(samples);
                Ok(())
            }
        }
    }

    /// The start of a row, with 8 bits per sample.
    fn row(&self, y: usize, out: &mut [u8]) {
        let range = y * self.stride..y * self.stride + out.len();
        match &self.buffer {
            DecodingResult::U8(samples) => out.copy_from_slice(&samples[range]),
            DecodingResult::U16(samples) => out
                .iter_mut()
                .zip(&samples[range])
                .for_each(|(out, sample)| *out = narrow_sample(*sample)),
            _ => unreachable!("`Layout` allows only these"),
        }
    }
}

/// Returns the size that the JPEG has.
fn decode_jpeg(
    strip: &[u8],
    tables: Option<&[u8]>,
    layout: &Layout,
    out: &mut [u8],
) -> Result<(u32, u32)> {
    // Otherwise the decoder would collect all coefficients, or fill what is
    // missing with gray.
    if jpeg::Layout::read(strip)?.buffered {
        return Err(Error::UnsupportedFormat);
    }
    if !jpeg::is_complete(strip) {
        return Err(Error::invalid("a JPEG in the TIFF is truncated"));
    }

    // The tables are a JPEG without a picture: its end and the start of the strip
    // are left out.
    let joined = tables.map(|tables| [&tables[..tables.len() - 2], &strip[2..]].concat());
    let strip = joined.as_deref().unwrap_or(strip);
    let (max_width, max_height) = layout.chunk;
    let options = DecoderOptions::default()
        .set_max_width(max_width as usize)
        .set_max_height(max_height as usize);
    let mut decoder = JpegDecoder::new_with_options(ZCursor::new(strip), options);
    decoder.decode_headers().map_err(Error::invalid)?;

    let input = decoder.input_colorspace();
    let input = input.ok_or_else(|| Error::invalid("a JPEG in the TIFF has no colors"))?;
    let output = match (layout.color, input) {
        (Color::YCbCr, _) => ColorSpace::RGB,
        (_, ColorSpace::YCCK) => ColorSpace::CMYK,
        // Whatever the JPEG says about them, the TIFF knows it better.
        (_, input) => input,
    };
    if input.num_components() != layout.delivered {
        return Err(Error::invalid("a JPEG in the TIFF has other colors"));
    }
    decoder.set_options(options.jpeg_set_out_colorspace(output));

    let (width, height) = decoder.dimensions().unwrap_or_default();
    let size = decoder.output_buffer_size().unwrap_or(usize::MAX);
    let out = out
        .get_mut(..size)
        .ok_or_else(|| Error::invalid("a JPEG in the TIFF is too large"))?;
    decoder.decode_into(out).map_err(Error::invalid)?;
    // Not above the limits.
    Ok((width as u32, height as u32))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Color {
    Gray,
    Rgb,
    Cmyk,
    /// Only inside of JPEG, which is converted while it is decoded.
    YCbCr,
}

impl Color {
    fn samples(self) -> usize {
        match self {
            Self::Gray => 1,
            Self::Rgb | Self::YCbCr => 3,
            Self::Cmyk => 4,
        }
    }
}

/// Numbers of tags and their values, see the specification of TIFF 6.0:
/// https://www.itu.int/itudoc/itu-t/com16/tiff-fx/docs/tiff6.pdf
mod tag {
    pub const NEW_SUBFILE_TYPE: u16 = 254;
    pub const WIDTH: u16 = 256;
    pub const HEIGHT: u16 = 257;
    pub const BITS: u16 = 258;
    pub const COMPRESSION: u16 = 259;
    pub const PHOTOMETRIC: u16 = 262;
    pub const FILL_ORDER: u16 = 266;
    pub const STRIP_OFFSETS: u16 = 273;
    pub const ORIENTATION: u16 = 274;
    pub const SAMPLES: u16 = 277;
    pub const ROWS_PER_STRIP: u16 = 278;
    pub const STRIP_LENGTHS: u16 = 279;
    pub const PLANAR: u16 = 284;
    pub const PREDICTOR: u16 = 317;
    pub const TILE_WIDTH: u16 = 322;
    pub const TILE_HEIGHT: u16 = 323;
    pub const TILE_OFFSETS: u16 = 324;
    pub const TILE_LENGTHS: u16 = 325;
    pub const INK_SET: u16 = 332;
    pub const EXTRA_SAMPLES: u16 = 338;
    pub const SAMPLE_FORMAT: u16 = 339;
    pub const JPEG_TABLES: u16 = 347;
    pub const PROFILE: u16 = 34675;
    pub const DNG_VERSION: u16 = 50706;
}

/// The first picture of a file.
pub struct Layout {
    width: u32,
    height: u32,
    color: Color,
    /// 8 or 16.
    bits: u16,
    /// White is 0, and it is not turned around yet when a strip is read.
    inverted: bool,
    alpha: bool,
    premultiplied: bool,
    /// Every sample has strips of its own.
    planar: bool,
    tiled: bool,
    jpeg: bool,
    /// Samples per pixel of a strip after decompressing, without those that the
    /// crate leaves out.
    delivered: usize,
    /// Stored size of a strip or a tile.
    chunk: (u32, u32),
    chunks: u32,
    orientation: Orientation,
    directory: Directory,
}

impl Layout {
    fn of_file(data: &[u8]) -> Result<Self> {
        let file = Parts {
            size: data.len() as u64,
            parts: &[(0, data)],
        };
        Self::read(&file).map_err(|stop| match stop {
            Stop::Failed(err) => err,
            Stop::Missing(_) => Error::invalid("the TIFF is truncated"),
        })
    }

    pub fn read(file: &Parts) -> Result<Self, Stop> {
        let directory = Directory::read(file)?;
        let number = |tag, default| -> Result<u64, Stop> {
            Ok(directory.number(file, tag)?.unwrap_or(default))
        };
        let unsupported = || Err(Stop::Failed(Error::UnsupportedFormat));

        // Raw photos of cameras start with a small preview.
        let is_preview = number(tag::NEW_SUBFILE_TYPE, 0)? & 1 == 1;
        if is_preview || directory.find(tag::DNG_VERSION).is_some() {
            return unsupported();
        }

        let side = |tag| {
            let side = u32::try_from(number(tag, 0)?).unwrap_or(0);
            match side {
                0 => Err(invalid("the TIFF has no size")),
                side => Ok(side),
            }
        };
        let (width, height) = (side(tag::WIDTH)?, side(tag::HEIGHT)?);

        let (jpeg, lzw) = match number(tag::COMPRESSION, 1)? {
            // Nothing, two numbers of Deflate, and PackBits.
            1 | 8 | 32946 | 32773 => (false, false),
            5 => (false, true),
            7 => (true, false),
            _ => return unsupported(),
        };
        // There is no default, but it is always there in a picture.
        let photometric = number(tag::PHOTOMETRIC, u64::MAX)?;
        let color = match photometric {
            0 | 1 => Color::Gray,
            2 => Color::Rgb,
            5 => Color::Cmyk,
            6 if jpeg => Color::YCbCr,
            _ => return unsupported(),
        };
        let white_is_zero = photometric == 0;

        let samples = number(tag::SAMPLES, 1)?;
        let samples = usize::try_from(samples).unwrap_or(usize::MAX);
        if samples > MAX_SAMPLES {
            return unsupported();
        }
        let same = |tag, default| -> Result<Option<u64>, Stop> {
            let values = directory.numbers(file, tag)?.unwrap_or(vec![default]);
            let is_same = values.iter().all(|value| *value == values[0]);
            Ok(values.first().copied().filter(|_| is_same))
        };
        let bits = match same(tag::BITS, 1)? {
            Some(8) => 8,
            Some(16) if !jpeg => 16,
            _ => return unsupported(),
        };
        // Whole numbers without a sign, the usual order of bits, and real CMYK.
        if same(tag::SAMPLE_FORMAT, 1)? != Some(1)
            || number(tag::FILL_ORDER, 1)? != 1
            || color == Color::Cmyk && number(tag::INK_SET, 1)? != 1
        {
            return unsupported();
        }

        let extra = directory.numbers(file, tag::EXTRA_SAMPLES)?;
        let extra = extra.unwrap_or_default();
        let colors = samples
            .checked_sub(extra.len())
            .ok_or_else(|| invalid("the TIFF has more extra samples than samples"))?;
        // Some programs do not describe the transparency of RGBA.
        let undescribed = color == Color::Rgb && colors == 4;
        let is_gray_with_more = color == Color::Gray && colors > 1;
        if colors != color.samples() && !undescribed && !is_gray_with_more {
            return unsupported();
        }
        // 1 is premultiplied, 2 is not, and 0 is something else.
        let alpha = undescribed || matches!(extra.first(), Some(1 | 2)) && !is_gray_with_more;
        let premultiplied = alpha && extra.first() == Some(&1);

        let planar = samples > 1
            && match number(tag::PLANAR, 1)? {
                1 => false,
                2 => true,
                _ => return Err(invalid("the TIFF has an unknown order of samples")),
            };
        // The crate leaves out what follows, but not for gray.
        let delivered = match planar {
            true => 1,
            false if jpeg || color == Color::Gray => samples,
            false => color.samples() + usize::from(alpha),
        };
        let predictor = number(tag::PREDICTOR, 1)?;
        let is_supported = match (jpeg, predictor) {
            (true, _) => color != Color::YCbCr || samples == 3 && !planar,
            // The crate makes mistakes with both if it has to leave something out.
            (false, 2) => planar || delivered == samples,
            (false, 1) => planar || delivered == samples || !lzw,
            (false, _) => false,
        };
        if !is_supported || !jpeg && white_is_zero && samples > 1 {
            return unsupported();
        }

        let tiled = directory.find(tag::TILE_WIDTH).is_some();
        let chunk = match tiled {
            true => (side(tag::TILE_WIDTH)?, side(tag::TILE_HEIGHT)?),
            false => {
                let rows = number(tag::ROWS_PER_STRIP, height.into())?;
                let rows = rows.min(height.into()) as u32;
                (width, rows)
            }
        };
        if chunk.1 == 0 {
            return Err(invalid("the TIFF has empty strips"));
        }
        let planes = if planar { samples as u64 } else { 1 };
        let chunks = u64::from(width.div_ceil(chunk.0)) * u64::from(height.div_ceil(chunk.1));
        let chunks = u32::try_from(chunks.saturating_mul(planes))
            .map_err(|_| Error::TooLarge("the TIFF has too many tiles".into()))?;

        let orientation = number(tag::ORIENTATION, 1)?;
        let layout = Self {
            width,
            height,
            color,
            bits,
            inverted: jpeg && white_is_zero,
            alpha,
            premultiplied,
            planar,
            tiled,
            jpeg,
            delivered,
            chunk,
            chunks,
            orientation: Orientation::from_exif(orientation.try_into().unwrap_or(1)),
            directory,
        };
        // Most files that are cut off are recognised by this.
        layout.place_in(file, chunks - 1)?;
        Ok(layout)
    }

    pub fn header(&self) -> Header {
        Header {
            shape: self.shape(),
            orientation: self.orientation,
            memory: self.memory(),
        }
    }

    fn shape(&self) -> Shape {
        Shape::new(self.width, self.height, self.alpha)
    }

    fn memory(&self) -> u64 {
        let buffer = match self.is_direct() {
            true => 0,
            false => self.stored_bytes(),
        };
        let joined = match self.planar {
            true => {
                let (width, height) = self.largest_part();
                let pixels = u64::from(width) * u64::from(height);
                pixels.saturating_mul(self.pixel_samples() as u64)
            }
            false => 0,
        };
        let jpeg = match (self.jpeg, self.directory.find(tag::JPEG_TABLES)) {
            (false, _) => 0,
            (true, None) => memory(buffer, JPEG),
            // They are put before every strip, in a copy of it.
            (true, Some(_)) => memory(buffer, JPEG)
                .saturating_add(buffer)
                .saturating_add(JPEG_OVERHEAD),
        };
        let profile = self.directory.find(tag::PROFILE);
        let profile = profile.map_or(0, |entry| entry.count);
        let profile = match profile <= MAX_PROFILE as u64 {
            true => profile,
            // Not copied.
            false => 0,
        };
        let chunks = u64::from(self.chunks) * CHUNK;
        [buffer, joined, jpeg, chunks, profile]
            .into_iter()
            .fold(self.shape().bytes(), u64::saturating_add)
    }

    /// Whether strips can be read right into the image. A file can be one single
    /// strip, a buffer for it would double the memory.
    fn is_direct(&self) -> bool {
        let fits = match self.color {
            Color::Gray => self.delivered == 1 + usize::from(self.alpha),
            Color::Rgb => true,
            Color::Cmyk | Color::YCbCr => false,
        };
        fits && self.bits == 8 && !self.planar && !self.tiled && !self.jpeg
    }

    /// Samples of a pixel in the buffer that becomes the image.
    fn pixel_samples(&self) -> usize {
        match self.planar {
            true => self.color.samples() + usize::from(self.alpha),
            false => self.delivered,
        }
    }

    fn across(&self) -> u32 {
        self.width.div_ceil(self.chunk.0)
    }

    fn chunks_per_plane(&self) -> u32 {
        self.across() * self.height.div_ceil(self.chunk.1)
    }

    /// Size of the largest strip or tile, without what is outside of the image.
    fn largest_part(&self) -> (u32, u32) {
        (self.chunk.0.min(self.width), self.chunk.1.min(self.height))
    }

    /// The same for one of them.
    fn size_of(&self, chunk: u32) -> (u32, u32) {
        let chunk = chunk % self.chunks_per_plane();
        let left = chunk % self.across() * self.chunk.0;
        let top = chunk / self.across() * self.chunk.1;
        (
            self.chunk.0.min(self.width - left),
            self.chunk.1.min(self.height - top),
        )
    }

    /// Memory of a strip or a whole tile after decompressing.
    fn stored_bytes(&self) -> u64 {
        let pixels = u64::from(self.chunk.0) * u64::from(self.chunk.1);
        pixels
            .saturating_mul(self.delivered as u64)
            .saturating_mul((self.bits / 8).into())
    }

    /// With JPEG.
    fn strip<'a>(&self, data: &'a [u8], chunk: u32) -> Result<&'a [u8]> {
        let file = Parts {
            size: data.len() as u64,
            parts: &[(0, data)],
        };
        let (position, len) = self.place_in(&file, chunk).map_err(|stop| match stop {
            Stop::Failed(err) => err,
            Stop::Missing(_) => Error::invalid("the TIFF is truncated"),
        })?;
        // A copy of it is part of the estimate.
        if len > self.stored_bytes().saturating_add(JPEG_OVERHEAD) {
            return Err(Error::invalid("a JPEG in the TIFF is too large"));
        }
        // Both are inside of the file.
        Ok(&data[position as usize..][..len as usize])
    }

    /// Where a strip or tile starts, and its length.
    fn place_in(&self, file: &Parts, chunk: u32) -> Result<(u64, u64), Stop> {
        let (offsets, lengths) = match self.tiled {
            true => (tag::TILE_OFFSETS, tag::TILE_LENGTHS),
            false => (tag::STRIP_OFFSETS, tag::STRIP_LENGTHS),
        };
        let value = |tag| match self.directory.find(tag) {
            Some(entry) if entry.count == u64::from(self.chunks) => {
                self.directory.value(file, &entry, chunk.into())
            }
            _ => Err(invalid("the TIFF has a wrong number of strips")),
        };
        let (position, len) = (value(offsets)?, value(lengths)?);
        match position.checked_add(len) {
            Some(end) if end <= file.size => Ok((position, len)),
            _ => Err(invalid("the TIFF is truncated")),
        }
    }

    /// What the strips with JPEG have in common.
    fn tables<'a>(&self, data: &'a [u8]) -> Result<Option<&'a [u8]>> {
        let Some(entry) = self.directory.find(tag::JPEG_TABLES) else {
            return Ok(None);
        };
        let tables = entry.bytes().and_then(|range| data.get(range));
        match tables {
            // Start and end of a JPEG.
            Some(tables) if tables.len() >= 4 && tables.len() as u64 <= JPEG_OVERHEAD => {
                Ok(Some(tables))
            }
            _ => Err(Error::invalid("the TIFF has damaged tables")),
        }
    }

    /// Damaged metadata does not make a picture unusable.
    fn profile(&self, data: &[u8]) -> Option<Vec<u8>> {
        let entry = self.directory.find(tag::PROFILE)?;
        let profile = data.get(entry.bytes()?)?;
        is_usable_profile(profile.len()).then(|| profile.to_vec())
    }

    /// One row of 8-bit samples to RGB or RGBA.
    fn convert(&self, from: &[u8], to: &mut [u8], shape: Shape) {
        let pixels = from.chunks_exact(self.pixel_samples());
        for (from, to) in pixels.zip(to.chunks_exact_mut(shape.channels())) {
            let color = match self.color {
                Color::Gray => [from[0]; 3],
                Color::Rgb | Color::YCbCr => [from[0], from[1], from[2]],
                // Like for a JPEG: how much light is left by each ink and by black.
                Color::Cmyk => [from[0], from[1], from[2]].map(|ink| {
                    let light = (MAX_8 - u32::from(ink)) * (MAX_8 - u32::from(from[3]));
                    div_round(light, MAX_8) as u8
                }),
            };
            to[..3].copy_from_slice(&color);
            if shape.alpha {
                to[3] = from[self.color.samples()];
            }
        }
    }
}

/// What is in memory of a file: pieces, and where they start.
pub struct Parts<'a> {
    pub size: u64,
    pub parts: &'a [(u64, &'a [u8])],
}

pub enum Stop {
    /// This position is not in memory.
    Missing(u64),
    Failed(Error),
}

impl From<Error> for Stop {
    fn from(err: Error) -> Self {
        Self::Failed(err)
    }
}

fn invalid(reason: &'static str) -> Stop {
    Stop::Failed(Error::invalid(reason))
}

impl<'a> Parts<'a> {
    fn get(&self, position: u64, len: u64) -> Result<&'a [u8], Stop> {
        let end = position.checked_add(len);
        if end.is_none_or(|end| end > self.size) {
            return Err(invalid("the TIFF is truncated"));
        }
        self.parts
            .iter()
            .find_map(|(start, part)| {
                let from = usize::try_from(position.checked_sub(*start)?).ok()?;
                part.get(from..from.checked_add(usize::try_from(len).ok()?)?)
            })
            .ok_or(Stop::Missing(position))
    }
}

/// Everything that describes one picture, sorted out but not read yet.
struct Directory {
    order: Order,
    entries: Vec<Entry>,
}

#[derive(Clone, Copy)]
struct Entry {
    tag: u16,
    /// Bytes of one value. `None` for a type that is not known.
    size: Option<u64>,
    /// Whether it is a whole number without a sign, or bytes.
    is_number: bool,
    count: u64,
    /// Of the first value in the file.
    position: u64,
}

impl Entry {
    /// Values that are only bytes.
    fn bytes(&self) -> Option<Range<usize>> {
        let start = usize::try_from(self.position).ok()?;
        let len = usize::try_from(self.count).ok()?;
        (self.size == Some(1)).then_some(start..start.checked_add(len)?)
    }
}

#[derive(Clone, Copy)]
enum Order {
    Little,
    Big,
}

impl Order {
    fn number(self, bytes: &[u8]) -> u64 {
        let add = |number: u64, byte: &u8| number << 8 | u64::from(*byte);
        match self {
            Self::Little => bytes.iter().rev().fold(0, add),
            Self::Big => bytes.iter().fold(0, add),
        }
    }
}

impl Directory {
    fn read(file: &Parts) -> Result<Self, Stop> {
        let head = file.get(0, 8)?;
        let order = match head[0] {
            b'I' => Order::Little,
            _ => Order::Big,
        };
        // Both kinds differ only in the size of their numbers.
        let is_big = order.number(&head[2..4]) == 43;
        let (count_len, number_len, start) = match is_big {
            true => {
                let head = file.get(0, 16)?;
                if order.number(&head[4..6]) != 8 {
                    return Err(invalid("the TIFF has an unknown size of numbers"));
                }
                (8, 8, order.number(&head[8..16]))
            }
            false => (2, 4, order.number(&head[4..8])),
        };

        let count = order.number(file.get(start, count_len)?);
        if count > MAX_ENTRIES {
            return Err(invalid("the TIFF has too many tags"));
        }
        let entry_len = 4 + 2 * number_len;
        let first = start + count_len;
        let data = file.get(first, count * entry_len)?;

        let mut entries = Vec::with_capacity(count as usize);
        for (index, data) in (0..).zip(data.chunks_exact(entry_len as usize)) {
            let (kind, rest) = data[2..].split_at(2);
            let (count, value) = rest.split_at(number_len as usize);
            let kind = order.number(kind);
            let count = order.number(count);
            let size = match kind {
                1 | 2 | 6 | 7 => Some(1),
                3 | 8 => Some(2),
                4 | 9 | 11 | 13 => Some(4),
                5 | 10 | 12 | 16 | 17 | 18 => Some(8),
                _ => None,
            };
            // Small values are here, for others this is where they are.
            let is_here = size.is_some_and(|size: u64| size.saturating_mul(count) <= number_len);
            entries.push(Entry {
                tag: order.number(&data[..2]) as u16,
                size,
                is_number: matches!(kind, 1 | 3 | 4 | 13 | 16 | 18),
                count,
                position: match is_here {
                    true => first + index * entry_len + 4 + number_len,
                    false => order.number(value),
                },
            });
        }

        // Which one counts would depend on who reads it.
        entries.sort_by_key(|entry| entry.tag);
        if entries.windows(2).any(|pair| pair[0].tag == pair[1].tag) {
            return Err(invalid("the TIFF has a tag twice"));
        }
        Ok(Self { order, entries })
    }

    fn find(&self, tag: u16) -> Option<Entry> {
        let index = self.entries.binary_search_by_key(&tag, |entry| entry.tag);
        index.ok().map(|index| self.entries[index])
    }

    /// One of the values.
    fn value(&self, file: &Parts, entry: &Entry, index: u64) -> Result<u64, Stop> {
        let size = entry
            .size
            .filter(|_| entry.is_number && index < entry.count)
            .ok_or_else(|| invalid("a value of the TIFF is not a number"))?;
        let position = entry.position.saturating_add(index.saturating_mul(size));
        Ok(self.order.number(file.get(position, size)?))
    }

    fn number(&self, file: &Parts, tag: u16) -> Result<Option<u64>, Stop> {
        let entry = self.find(tag);
        entry.map(|entry| self.value(file, &entry, 0)).transpose()
    }

    /// For tags with one value per sample.
    fn numbers(&self, file: &Parts, tag: u16) -> Result<Option<Vec<u64>>, Stop> {
        let Some(entry) = self.find(tag) else {
            return Ok(None);
        };
        if entry.count == 0 || entry.count > MAX_SAMPLES as u64 {
            return Err(invalid("the TIFF has a wrong number of values"));
        }
        let values = (0..entry.count).map(|index| self.value(file, &entry, index));
        values.collect::<Result<_, _>>().map(Some)
    }
}
