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

/// Variant in a URL, where the format is optional: `small` or `small.webp`.
pub fn is_url_variant(s: &str) -> bool {
    match s.contains('.') {
        true => is_variant_file(s),
        false => s.len() <= MAX_VARIANT_LEN && is_slug(s),
    }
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
            crate::DEFAULT_TENANT,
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
}
