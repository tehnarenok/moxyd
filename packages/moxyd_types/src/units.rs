//! Sizes and durations in the config: `512MiB`, `30s`. The only parser of them.

use std::{fmt, time::Duration};

use serde::{Deserializer, de};

const SIZES: [(&str, u64); 4] = [
    ("KiB", 1 << 10),
    ("MiB", 1 << 20),
    ("GiB", 1 << 30),
    ("B", 1),
];
/// In milliseconds. `ms` comes first, because it also ends with `s`.
const TIMES: [(&str, u64); 5] = [
    ("ms", 1),
    ("s", 1000),
    ("m", 60_000),
    ("h", 3_600_000),
    ("d", 86_400_000),
];

/// `B`, `KiB`, `MiB` or `GiB`. A number without a unit means bytes.
pub fn parse_size(text: &str) -> Option<u64> {
    number(text.trim()).or_else(|| with_unit(text, &SIZES))
}

/// `ms`, `s`, `m`, `h` or `d`. The unit is required.
pub fn parse_duration(text: &str) -> Option<Duration> {
    with_unit(text, &TIMES).map(Duration::from_millis)
}

/// In the largest unit without a rest, as one would write it in the config.
pub fn format_size(size: u64) -> String {
    format(size, &SIZES, "B")
}

/// Like [`format_size`]. Everything below a millisecond is cut off.
pub fn format_duration(duration: Duration) -> String {
    let millis = u64::try_from(duration.as_millis()).unwrap_or(u64::MAX);
    format(millis, &TIMES, "s")
}

fn format(value: u64, units: &[(&str, u64)], unit_of_zero: &str) -> String {
    let fitting = units.iter().filter(|(_, unit)| value.is_multiple_of(*unit));
    match fitting.max_by_key(|(_, factor)| *factor) {
        Some((unit, factor)) if value > 0 => format!("{}{unit}", value / factor),
        _ => format!("{value}{unit_of_zero}"),
    }
}

fn with_unit(text: &str, units: &[(&str, u64)]) -> Option<u64> {
    units.iter().find_map(|(unit, factor)| {
        let value = text.trim().strip_suffix(unit)?.trim_end();
        number(value)?.checked_mul(*factor)
    })
}

fn number(text: &str) -> Option<u64> {
    // `parse` alone would accept a leading plus.
    text.bytes()
        .all(|byte| byte.is_ascii_digit())
        .then(|| text.parse().ok())
        .flatten()
}

/// For `#[serde(deserialize_with)]`.
pub fn size<'de, D: Deserializer<'de>>(deserializer: D) -> Result<u64, D::Error> {
    struct Visitor;

    impl de::Visitor<'_> for Visitor {
        type Value = u64;

        fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
            f.write_str("a size such as `512MiB`, or a number of bytes")
        }

        fn visit_u64<E: de::Error>(self, value: u64) -> Result<u64, E> {
            Ok(value)
        }

        fn visit_i64<E: de::Error>(self, value: i64) -> Result<u64, E> {
            u64::try_from(value).map_err(|_| E::invalid_value(de::Unexpected::Signed(value), &self))
        }

        fn visit_str<E: de::Error>(self, value: &str) -> Result<u64, E> {
            parse_size(value).ok_or_else(|| E::invalid_value(de::Unexpected::Str(value), &self))
        }
    }

    deserializer.deserialize_any(Visitor)
}

/// Like [`size`], for a field with `#[serde(default)]`. `null` is an error, it
/// would look like "no limit".
pub fn optional_size<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<u64>, D::Error> {
    size(deserializer).map(Some)
}

/// For `#[serde(deserialize_with)]`.
pub fn duration<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Duration, D::Error> {
    struct Visitor;

    impl de::Visitor<'_> for Visitor {
        type Value = Duration;

        fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
            f.write_str("a duration such as `30s`")
        }

        fn visit_str<E: de::Error>(self, value: &str) -> Result<Duration, E> {
            parse_duration(value).ok_or_else(|| E::invalid_value(de::Unexpected::Str(value), &self))
        }
    }

    deserializer.deserialize_str(Visitor)
}

/// Like [`optional_size`].
pub fn optional_duration<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<Duration>, D::Error> {
    duration(deserializer).map(Some)
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn sizes() {
        for (text, bytes) in [
            ("512MiB", 512 << 20),
            ("2 GiB", 2 << 30),
            (" 1KiB ", 1024),
            ("7B", 7),
            // From a variable, where a number is always text.
            ("512", 512),
        ] {
            assert_eq!(parse_size(text), Some(bytes), "{text}");
        }
        for text in [
            "",
            "MiB",
            "512MB",
            "512M",
            "-1MiB",
            "+1MiB",
            "+1",
            "1.5GiB",
            "99999999999GiB",
            "99999999999999999999",
        ] {
            assert_eq!(parse_size(text), None, "{text}");
        }

        assert_eq!(size(json!(42)).unwrap(), 42);
        assert_eq!(size(json!("1KiB")).unwrap(), 1024);
        assert_eq!(optional_size(json!(42)).unwrap(), Some(42));
        for bad in [json!(-1), json!(1.5), json!(true), json!(null)] {
            assert!(size(&bad).is_err(), "{bad}");
            assert!(optional_size(&bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn formatting() {
        for (millis, expected) in [
            (0, "0s"),
            (1, "1ms"),
            (1500, "1500ms"),
            (30_000, "30s"),
            (90_000, "90s"),
            (300_000, "5m"),
            (86_400_000, "1d"),
            (90 * 86_400_000, "90d"),
            (25 * 3_600_000, "25h"),
        ] {
            let duration = Duration::from_millis(millis);
            assert_eq!(format_duration(duration), expected);
            assert_eq!(parse_duration(expected), Some(duration));
        }
        for (size, expected) in [
            (0, "0B"),
            (1, "1B"),
            (1025, "1025B"),
            (1536 << 10, "1536KiB"),
            (512 << 20, "512MiB"),
            (3 << 30, "3GiB"),
        ] {
            assert_eq!(format_size(size), expected);
            assert_eq!(parse_size(expected), Some(size));
        }
    }

    #[test]
    fn durations() {
        for (text, millis) in [
            ("500ms", 500),
            ("30s", 30_000),
            ("5m", 300_000),
            ("24h", 86_400_000),
            ("7 d", 604_800_000),
        ] {
            let expected = Duration::from_millis(millis);
            assert_eq!(parse_duration(text), Some(expected), "{text}");
            assert_eq!(duration(json!(text)).unwrap(), expected, "{text}");
        }
        for text in [
            "",
            "h",
            "24",
            "+1h",
            "-1h",
            "1.5h",
            "1w",
            "99999999999999999d",
        ] {
            assert_eq!(parse_duration(text), None, "{text}");
        }
        for bad in [json!(30), json!(null)] {
            assert!(duration(&bad).is_err(), "{bad}");
            assert!(optional_duration(&bad).is_err(), "{bad}");
        }
    }
}
