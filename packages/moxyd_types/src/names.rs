use std::fmt;

const MAX_NAME_LEN: usize = 64;
const MAX_VALUE_LEN: usize = 128;
/// Leaves room for the suffix of a temporary file within the usual 255 bytes.
const MAX_VARIANT_LEN: usize = 200;

/// Name of a bucket or a tenant: `[a-z][a-z0-9_-]*`
pub fn is_name(s: &str) -> bool {
    s.len() <= MAX_NAME_LEN && is_slug(s)
}

/// Value of a tenant parameter: `[A-Za-z0-9._-]+`, but not `.`, `..` or `_`.
pub fn is_value(s: &str) -> bool {
    !matches!(s, "" | "." | ".." | "_")
        && s.len() <= MAX_VALUE_LEN
        && s.bytes()
            .all(|b| matches!(b, b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'.' | b'_' | b'-'))
}

/// Stored file of a variant, which always has a format:
/// `[a-z][a-z0-9_-]*\.[a-z0-9]+`
pub fn is_variant_file(s: &str) -> bool {
    s.len() <= MAX_VARIANT_LEN
        && s.split_once('.')
            .is_some_and(|(name, format)| is_slug(name) && is_format(format))
}

/// Variant in a URL, where the format is optional: `small`, `small.webp` or
/// `zoom@2_1_0.webp`.
pub fn is_url_variant(s: &str) -> bool {
    UrlVariant::parse(s).is_some()
}

/// The parts of a variant in a URL.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct UrlVariant<'a> {
    pub name: &'a str,
    pub tile: Option<Tile>,
    pub format: Option<&'a str>,
}

impl<'a> UrlVariant<'a> {
    pub fn parse(s: &'a str) -> Option<Self> {
        let (rest, format) = match s.split_once('.') {
            Some((rest, format)) => (rest, Some(format)),
            None => (s, None),
        };
        let (name, tile) = match rest.split_once('@') {
            Some((name, tile)) => (name, Some(Tile::parse(tile)?)),
            None => (rest, None),
        };
        let valid = s.len() <= MAX_VARIANT_LEN && is_slug(name) && format.is_none_or(is_format);
        valid.then_some(Self { name, tile, format })
    }
}

/// Place of a tile: `<z>_<x>_<y>` in a URL.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Tile {
    /// The level. 0 is the whole image in one tile.
    pub z: u32,
    /// Column, from the left.
    pub x: u32,
    /// Row, from the top.
    pub y: u32,
}

impl Tile {
    fn parse(s: &str) -> Option<Self> {
        let mut numbers = s.split('_').map(tile_number);
        let tile = Self {
            z: numbers.next()??,
            x: numbers.next()??,
            y: numbers.next()??,
        };
        numbers.next().is_none().then_some(tile)
    }
}

impl fmt::Display for Tile {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}_{}_{}", self.z, self.x, self.y)
    }
}

/// Without leading zeros, so that a tile has one URL.
fn tile_number(s: &str) -> Option<u32> {
    let decimal = s.bytes().all(|b| b.is_ascii_digit()) && (s == "0" || !s.starts_with('0'));
    decimal.then(|| s.parse().ok()).flatten()
}

fn is_slug(s: &str) -> bool {
    s.starts_with(|c: char| c.is_ascii_lowercase())
        && s.bytes()
            .all(|b| matches!(b, b'a'..=b'z' | b'0'..=b'9' | b'_' | b'-'))
}

fn is_format(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|b| matches!(b, b'a'..=b'z' | b'0'..=b'9'))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names() {
        for ok in ["a", "my-bucket", "a_1", "files", &"a".repeat(64)] {
            assert!(is_name(ok), "{ok}");
        }
        for bad in [
            "",
            "_default",
            "1a",
            "-a",
            "A",
            "aB",
            "a.b",
            "a/b",
            "a\n",
            "é",
            "*",
            &"a".repeat(65),
        ] {
            assert!(!is_name(bad), "{bad:?}");
        }
    }

    #[test]
    fn values() {
        for ok in ["1", "a.b", "...", "__", "-", "A_z-9.", &"a".repeat(128)] {
            assert!(is_value(ok), "{ok}");
        }
        for bad in [
            "",
            ".",
            "..",
            "_",
            "a/b",
            "a b",
            "a\n",
            "é",
            "a\0",
            "*",
            &"a".repeat(129),
        ] {
            assert!(!is_value(bad), "{bad:?}");
        }
    }

    #[test]
    fn variants() {
        let longest = format!("{}.webp", "a".repeat(195));
        for ok in ["small_1f9c03ab.webp", "a.b", "a-b.1", &longest] {
            assert!(is_variant_file(ok), "{ok}");
            assert!(is_url_variant(ok), "{ok}");
        }
        for only_in_urls in ["small", "a", &"a".repeat(200)] {
            assert!(!is_variant_file(only_in_urls), "{only_in_urls}");
            assert!(is_url_variant(only_in_urls), "{only_in_urls}");
        }
        for bad in [
            "",
            "small.",
            ".webp",
            crate::ORIG_NAME,
            "_orig.webp",
            "a.b.c",
            "a/b.webp",
            "A.webp",
            "A",
            "a.WEBP",
            "../a.webp",
            "a.webp\n",
            "*",
            &"a".repeat(201),
            &format!("a{longest}"),
        ] {
            assert!(!is_variant_file(bad), "{bad:?}");
            assert!(!is_url_variant(bad), "{bad:?}");
        }
    }
    #[test]
    fn tiles() {
        let longest = format!("{}@1_2_3.webp", "a".repeat(189));
        for (text, name, tile, format) in [
            ("zoom@0_0_0", "zoom", [0, 0, 0], None),
            ("zoom@4_10_2.webp", "zoom", [4, 10, 2], Some("webp")),
            (&longest, &"a".repeat(189), [1, 2, 3], Some("webp")),
            ("a-b_1@1_0_4294967295", "a-b_1", [1, 0, u32::MAX], None),
        ] {
            let [z, x, y] = tile;
            let expected = UrlVariant {
                name,
                tile: Some(Tile { z, x, y }),
                format,
            };
            assert_eq!(UrlVariant::parse(text), Some(expected), "{text}");
            let suffix = format.map(|format| format!(".{format}"));
            let suffix = suffix.unwrap_or_default();
            assert_eq!(format!("{name}@{}{suffix}", Tile { z, x, y }), text);
            assert!(!is_variant_file(text), "{text}");
        }
        for bad in [
            "zoom@",
            "zoom@1",
            "zoom@1_0",
            "zoom@1_0_0_0",
            "zoom@01_0_0",
            "zoom@1_00_0",
            "zoom@1_0_+1",
            "zoom@1_0_-1",
            "zoom@1__0",
            "zoom@1_0_0_",
            "zoom@1_0_4294967296",
            "zoom@1_0_0.",
            "zoom@1_0_0.webp.webp",
            "zoom@1_0_0@1_0_0",
            "zoom.webp@1_0_0",
            "@1_0_0",
            "_orig@1_0_0",
            &format!("a{longest}"),
        ] {
            assert!(!is_url_variant(bad), "{bad:?}");
        }
    }
}
