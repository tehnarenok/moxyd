//! What a request says, without a decision about it.

mod body;
mod conditions;

use axum::http::{
    HeaderMap,
    header::{ACCEPT, COOKIE},
};
use moxyd_auth::ROOT;
use moxyd_core::{Credentials, OutputFormat};

pub use body::{Lent, drain};
pub use conditions::{RequestedRange, matches_etag, range};

use crate::{error::Refusal, response::format_name};

/// More than two are not expected. Without a limit, one request could cause any
/// amount of work.
const MAX_TOKEN_COOKIES: usize = 4;

/// What follows `/moxyd`, with its slash. `None` for a path outside of it.
pub fn inside_moxyd(path: &str) -> Option<&str> {
    path.strip_prefix('/')?
        .strip_prefix(ROOT)
        .filter(|rest| rest.starts_with('/'))
}

/// Only collects them, `Core` checks them.
pub fn credentials<'a>(
    query: &'a str,
    headers: &'a HeaderMap,
    cookie: &str,
) -> Result<Credentials<'a>, Refusal> {
    let mut tokens = query
        .split('&')
        .filter_map(|pair| pair.split_once('='))
        .filter_map(|(name, value)| (name == "token").then_some(value));
    let upload_token = tokens.next();
    if tokens.next().is_some() {
        return Err(Refusal::REPEATED_TOKEN);
    }

    // As bytes: the value of another cookie does not have to be text.
    let cookies = headers
        .get_all(COOKIE)
        .iter()
        .flat_map(|header| header.as_bytes().split(|&byte| byte == b';'))
        .filter_map(|pair| {
            let (name, value) = pair.split_at(pair.iter().position(|&byte| byte == b'=')?);
            (name.trim_ascii() == cookie.as_bytes()).then(|| value[1..].trim_ascii())
        })
        .filter_map(|value| std::str::from_utf8(value).ok())
        .take(MAX_TOKEN_COOKIES)
        .collect();

    Ok(Credentials {
        query,
        upload_token,
        cookies,
    })
}

/// Formats that are named and not refused with `q=0`. Order, other weights and
/// wildcards do not count.
pub fn accepted(headers: &HeaderMap) -> Vec<OutputFormat> {
    let ranges: Vec<_> = headers
        .get_all(ACCEPT)
        .iter()
        .filter_map(|header| header.to_str().ok())
        .flat_map(|header| header.split(','))
        .filter(|range| !is_refused(range))
        .filter_map(|range| range.split(';').next())
        .map(|media_type| media_type.trim().to_ascii_lowercase())
        .collect();
    OutputFormat::ALL
        .into_iter()
        .filter(|&format| {
            let name = format_name(format);
            ranges
                .iter()
                .any(|range| range.strip_prefix("image/") == Some(name))
        })
        .collect()
}

fn is_refused(range: &str) -> bool {
    range.split(';').skip(1).any(|parameter| {
        parameter.split_once('=').is_some_and(|(name, value)| {
            name.trim().eq_ignore_ascii_case("q") && value.trim().parse() == Ok(0.0_f32)
        })
    })
}

#[cfg(test)]
mod tests {
    use axum::http::{HeaderName, HeaderValue};

    use super::*;

    fn headers(name: HeaderName, values: &[&[u8]]) -> HeaderMap {
        let values = values.iter().map(|value| {
            let value = HeaderValue::from_bytes(value).unwrap();
            (name.clone(), value)
        });
        values.collect()
    }

    #[test]
    fn paths_inside_moxyd() {
        assert_eq!(inside_moxyd("/moxyd/a/b"), Some("/a/b"));
        assert_eq!(inside_moxyd("/moxyd/"), Some("/"));
        for path in [
            "",
            "/",
            "/moxyd",
            "/moxydx/b",
            "moxyd/a",
            "//moxyd/a",
            "/Moxyd/a",
            "/a/moxyd/b",
            "*",
        ] {
            assert_eq!(inside_moxyd(path), None, "{path}");
        }
    }

    #[test]
    fn accepted_formats() {
        use OutputFormat::{Jpeg, Png, Webp};

        for (values, expected) in [
            (&[][..], &[][..]),
            (&["*/*"], &[]),
            (&["image/*"], &[]),
            (&["text/html, image/avif"], &[]),
            (&["image/webp"], &[Webp]),
            (&["IMAGE/WebP ; q=0.1 ,image/*;q=0.8"], &[Webp]),
            (&["image/webp;q=0"], &[]),
            (&["image/webp; Q = 0.000, image/png;q=0.001"], &[Png]),
            (&["image/webp;v=0"], &[Webp]),
            (&["image/webp", "image/jpeg,image/png"], &[Jpeg, Png, Webp]),
            (&["image/webpx, ximage/webp, webp"], &[]),
        ] {
            let values: Vec<_> = values.iter().map(|value| value.as_bytes()).collect();
            assert_eq!(accepted(&headers(ACCEPT, &values)), expected, "{values:?}");
        }
    }

    #[test]
    fn collected_credentials() {
        let cookies = headers(
            COOKIE,
            &[
                b"a=\xff; t=1;t=2 ; tt=x; t",
                b"T=x; t=a=b; t=\xff; t=4; t=5",
            ],
        );
        let query = "sig=s&token=x.y&utm_source=a&tokens=z";
        let found = credentials(query, &cookies, "t").unwrap();
        assert_eq!(found.query, query);
        assert_eq!(found.upload_token, Some("x.y"));
        assert_eq!(found.cookies, ["1", "2", "a=b", "4"]);

        let none = HeaderMap::new();
        let found = credentials("", &none, "t").unwrap();
        assert_eq!((found.upload_token, found.cookies.len()), (None, 0));
        assert!(credentials("token=a&b=c&token=a", &none, "t").is_err());
    }
}
