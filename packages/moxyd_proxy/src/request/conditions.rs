//! `If-None-Match`, `If-Range` and `Range`.

use axum::http::{
    HeaderMap, HeaderName,
    header::{IF_NONE_MATCH, IF_RANGE, RANGE},
};

/// The only range of a request. Its size is not known yet.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RequestedRange {
    /// Both included. `None`: until the end.
    From(u64, Option<u64>),
    /// This many bytes at the end.
    Last(u64),
}

/// `If-None-Match`, compared weakly. `*` does not match: without the storage
/// nobody knows whether the object exists.
pub fn matches_etag(headers: &HeaderMap, etag: &str) -> bool {
    headers
        .get_all(IF_NONE_MATCH)
        .iter()
        .filter_map(|header| header.to_str().ok())
        .any(|header| {
            let mut rest = header;
            // A tag can contain a comma, so the list cannot just be split.
            while let Some((tag, after)) = next_tag(rest) {
                if tag == etag {
                    return true;
                }
                rest = after;
            }
            false
        })
}

/// The next tag without quotes, and what follows it. `None` at the end, or if
/// the rest is not a list of tags.
fn next_tag(list: &str) -> Option<(&str, &str)> {
    let list = list.trim_start_matches([' ', '\t', ',']);
    list.strip_prefix("W/")
        .unwrap_or(list)
        .strip_prefix('"')?
        .split_once('"')
}

/// `None` if the whole file is to be sent: also for several ranges, another
/// unit, invalid syntax, and an `If-Range` that is not exactly `etag`.
pub fn range(headers: &HeaderMap, etag: &str) -> Option<RequestedRange> {
    if headers.contains_key(IF_RANGE) {
        let known = single(headers, IF_RANGE)?;
        let known = known.strip_prefix('"')?.strip_suffix('"')?;
        if known != etag {
            return None;
        }
    }

    let (unit, range) = single(headers, RANGE)?.split_once('=')?;
    if !unit.trim().eq_ignore_ascii_case("bytes") {
        return None;
    }
    // With several ranges, one of these is not a number.
    let (start, end) = range.trim().split_once('-')?;
    match (start, end) {
        ("", count) => number(count).map(RequestedRange::Last),
        (start, "") => Some(RequestedRange::From(number(start)?, None)),
        (start, end) => {
            let (start, end) = (number(start)?, number(end)?);
            (start <= end).then_some(RequestedRange::From(start, Some(end)))
        }
    }
}

/// The value of a header that is there exactly once.
fn single(headers: &HeaderMap, name: HeaderName) -> Option<&str> {
    let mut values = headers.get_all(name).iter();
    match (values.next(), values.next()) {
        (Some(value), None) => value.to_str().ok().map(str::trim),
        _ => None,
    }
}

/// Only digits. One that is too large is still a number, and beyond the end of
/// every file.
fn number(text: &str) -> Option<u64> {
    (!text.is_empty() && text.bytes().all(|byte| byte.is_ascii_digit()))
        .then(|| text.parse().unwrap_or(u64::MAX))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn headers(values: &[(HeaderName, &str)]) -> HeaderMap {
        let values = values.iter();
        values
            .map(|(name, value)| (name.clone(), value.parse().unwrap()))
            .collect()
    }

    #[test]
    fn if_none_match() {
        for (value, expected) in [
            (r#""abc""#, true),
            (r#"W/"abc""#, true),
            (r#""x", W/"y" ,"abc""#, true),
            (r#""x,y","abc""#, true),
            (r#""x""#, false),
            (r#""x,abc""#, false),
            (r#""x", abc"#, false),
            ("abc", false),
            (r#""abc"#, false),
            ("*", false),
            ("", false),
        ] {
            let headers = headers(&[(IF_NONE_MATCH, value)]);
            assert_eq!(matches_etag(&headers, "abc"), expected, "{value}");
        }
        let two = headers(&[(IF_NONE_MATCH, r#""x""#), (IF_NONE_MATCH, r#""abc""#)]);
        assert!(matches_etag(&two, "abc"));
        assert!(!matches_etag(&HeaderMap::new(), "abc"));
    }

    #[test]
    fn ranges() {
        use RequestedRange::{From, Last};

        for (value, expected) in [
            ("bytes=0-0", Some(From(0, Some(0)))),
            ("bytes=5-", Some(From(5, None))),
            ("Bytes=5-9", Some(From(5, Some(9)))),
            ("bytes=-5", Some(Last(5))),
            ("bytes=-0", Some(Last(0))),
            ("bytes=99999999999999999999-", Some(From(u64::MAX, None))),
            ("bytes=9-5", None),
            ("bytes=0-0,2-3", None),
            ("bytes=0-,-1", None),
            ("bytes=-", None),
            ("bytes=", None),
            ("bytes=+1-2", None),
            ("bytes=a-b", None),
            ("bytes 0-1", None),
            ("items=0-1", None),
        ] {
            assert_eq!(
                range(&headers(&[(RANGE, value)]), "abc"),
                expected,
                "{value}"
            );
        }
        assert_eq!(range(&HeaderMap::new(), "abc"), None);
        let two = headers(&[(RANGE, "bytes=0-1"), (RANGE, "bytes=2-3")]);
        assert_eq!(range(&two, "abc"), None);
    }

    #[test]
    fn if_range() {
        for (value, expected) in [
            (r#""abc""#, true),
            (r#"W/"abc""#, false),
            (r#""x""#, false),
            ("abc", false),
            ("Sun, 27 Dec 2026 07:56:41 GMT", false),
        ] {
            let headers = headers(&[(RANGE, "bytes=1-"), (IF_RANGE, value)]);
            assert_eq!(range(&headers, "abc").is_some(), expected, "{value}");
        }
    }
}
