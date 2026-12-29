//! Writes TIFF files that programs seldom write: with any tags, not compressed.

pub const SHORT: u16 = 3;
pub const LONG: u16 = 4;
/// Such as a color profile.
pub const BYTES: u16 = 7;

/// Little-endian. Everything can be changed before `build`.
pub struct Tiff {
    /// Without the ones for strips. If there is a size of tiles, they are tiles.
    pub tags: Vec<(u16, u16, Vec<u32>)>,
    pub strips: Vec<Vec<u8>>,
    /// At the end of the file, as most programs write it.
    pub description_last: bool,
}

impl Tiff {
    /// `photometric` is 1 for gray, 2 for RGB and 5 for CMYK. 16-bit samples are
    /// little-endian too.
    pub fn new(size: (u32, u32), photometric: u32, samples: u32, bits: u32, data: &[u8]) -> Self {
        let row = (size.0 * samples * bits / 8) as usize;
        assert_eq!(data.len(), row * size.1 as usize);
        Self {
            tags: vec![
                (256, LONG, vec![size.0]),
                (257, LONG, vec![size.1]),
                (258, SHORT, vec![bits; samples as usize]),
                (259, SHORT, vec![1]),
                (262, SHORT, vec![photometric]),
                (277, SHORT, vec![samples]),
            ],
            strips: vec![data.to_vec()],
            description_last: true,
        }
    }

    pub fn rgb(size: (u32, u32), data: &[u8]) -> Self {
        Self::new(size, 2, 3, 8, data)
    }

    /// In place of a tag that is already there.
    pub fn tag(mut self, tag: u16, kind: u16, values: &[u32]) -> Self {
        self.tags.retain(|(other, ..)| *other != tag);
        self.tags.push((tag, kind, values.to_vec()));
        self
    }

    /// Cuts the only strip into some of `rows` rows.
    pub fn rows_per_strip(mut self, rows: u32) -> Self {
        let height = self.tags[1].2[0] as usize;
        let row = self.strips[0].len() / height;
        let strips = self.strips[0].chunks(row * rows as usize);
        self.strips = strips.map(<[u8]>::to_vec).collect();
        self.tag(278, LONG, &[rows])
    }

    pub fn description_first(mut self) -> Self {
        self.description_last = false;
        self
    }

    pub fn build(&self) -> Vec<u8> {
        let lengths: Vec<u32> = self.strips.iter().map(|strip| strip.len() as u32).collect();
        let total: u32 = lengths.iter().sum();

        let mut tags = self.tags.clone();
        let is_tiled = tags.iter().any(|(tag, ..)| *tag == 322);
        let (at, len) = if is_tiled { (324, 325) } else { (273, 279) };
        tags.push((at, LONG, lengths.clone()));
        tags.push((len, LONG, lengths.clone()));
        tags.sort_by_key(|(tag, ..)| *tag);
        let bytes = |kind: u16, values: &[u32]| -> Vec<u8> {
            let bytes = |value: &u32| match kind {
                SHORT => (*value as u16).to_le_bytes().to_vec(),
                LONG => value.to_le_bytes().to_vec(),
                _ => vec![*value as u8],
            };
            values.iter().flat_map(bytes).collect()
        };

        // Where things are does not change their size.
        let describe = |start: u32, mut pixels: u32| {
            let offsets: Vec<u32> = lengths
                .iter()
                .map(|len| {
                    pixels += len;
                    pixels - len
                })
                .collect();
            let mut entries = (tags.len() as u16).to_le_bytes().to_vec();
            let mut values = Vec::new();
            let after = start + 2 + 12 * tags.len() as u32 + 4;
            for (tag, kind, numbers) in &tags {
                let numbers = if *tag == at { &offsets } else { numbers };
                entries.extend(tag.to_le_bytes());
                entries.extend(kind.to_le_bytes());
                entries.extend((numbers.len() as u32).to_le_bytes());
                let mut value = bytes(*kind, numbers);
                if value.len() > 4 {
                    let position = after + values.len() as u32;
                    values.extend(value);
                    values.resize(values.len().next_multiple_of(2), 0);
                    value = position.to_le_bytes().to_vec();
                }
                value.resize(4, 0);
                entries.extend(value);
            }
            entries.extend([0; 4]);
            entries.extend(values);
            entries
        };

        let mut file = b"II*\0".to_vec();
        let pixels = self.strips.iter().flatten();
        match self.description_last {
            true => {
                file.extend((8 + total).to_le_bytes());
                file.extend(pixels);
                file.extend(describe(8 + total, 8));
            }
            false => {
                file.extend(8u32.to_le_bytes());
                let len = describe(8, 0).len() as u32;
                file.extend(describe(8, 8 + len));
                file.extend(pixels);
            }
        }
        file
    }
}
