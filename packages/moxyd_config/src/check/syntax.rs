//! Rules for values of `server` and `cors`.

use std::net::Ipv6Addr;

/// One segment of a URL that needs no escaping.
pub fn is_segment(text: &str) -> bool {
    !matches!(text, "" | "." | "..")
        && text.bytes().all(
            |b| matches!(b, b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'.' | b'_' | b'~' | b'-'),
        )
}

/// A `token` of RFC 9110.
pub fn is_cookie_name(text: &str) -> bool {
    !text.is_empty()
        && text
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&b))
}

/// `scheme://host[:port]`, written as browsers send it. Any other form would
/// never match a request.
pub fn check_origin(text: &str) -> Result<(), &'static str> {
    const FORM: &str = "must be `scheme://host[:port]`, without a path";

    let (scheme, authority) = text.split_once("://").ok_or(FORM)?;
    let (host, port) = match authority.rsplit_once(':') {
        // The last colon of `[::1]` is not in front of a port.
        Some((host, port)) if !port.ends_with(']') => (host, Some(port)),
        _ => (authority, None),
    };

    if text.bytes().any(|b| b.is_ascii_uppercase()) {
        return Err("must be in lower case, as browsers send it");
    }
    if !is_scheme(scheme) || !is_host(host) {
        return Err(FORM);
    }
    if let Some(port) = port {
        let valid = port.parse::<u16>().is_ok_and(|number| number > 0)
            && port.starts_with(|c: char| matches!(c, '1'..='9'));
        if !valid {
            return Err("invalid port");
        }
        if matches!((scheme, port), ("http", "80") | ("https", "443")) {
            return Err("must not have the default port, browsers do not send it");
        }
    }
    Ok(())
}

fn is_scheme(text: &str) -> bool {
    text.starts_with(|c: char| c.is_ascii_lowercase())
        && text
            .bytes()
            .all(|b| matches!(b, b'a'..=b'z' | b'0'..=b'9' | b'+' | b'-' | b'.'))
}

fn is_host(text: &str) -> bool {
    if let Some(ip) = text.strip_prefix('[') {
        return ip
            .strip_suffix(']')
            .is_some_and(|text| text.parse().is_ok_and(|ip| text == ipv6_in_browsers(ip)));
    }
    !text.is_empty()
        && text
            .bytes()
            .all(|b| matches!(b, b'a'..=b'z' | b'0'..=b'9' | b'.' | b'-' | b'_'))
}

/// The short form of RFC 5952, but never with dots: Rust writes
/// `::ffff:1.2.3.4`, browsers `::ffff:102:304`.
fn ipv6_in_browsers(ip: Ipv6Addr) -> String {
    match (ip.to_ipv4_mapped(), ip.segments()) {
        (Some(_), [.., high, low]) => format!("::ffff:{high:x}:{low:x}"),
        (None, _) => ip.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn origins() {
        for ok in [
            "https://app.example.com",
            "http://localhost:3000",
            "http://127.0.0.1:8080",
            "http://[::1]",
            "http://[::1]:3000",
            "http://[2001:db8::1:0:0:1]",
            "http://[::ffff:102:304]",
            "https://example.com:80",
            "capacitor://localhost",
        ] {
            assert_eq!(check_origin(ok), Ok(()), "{ok}");
        }
        for bad in [
            "",
            "null",
            "example.com",
            "//example.com",
            "https://",
            "https://:3000",
            "https://example.com/",
            "https://example.com/path",
            "https://example.com?a",
            "https://user@example.com",
            "https://*.example.com",
            "https://App.example.com",
            "HTTPS://example.com",
            "https://example.com:",
            "https://example.com:0",
            "https://example.com:+1",
            "https://example.com:080",
            "https://example.com:65536",
            "https://example.com:443",
            "http://example.com:80",
            "http://[::1",
            "http://[zz]",
            "http://[0:0:0:0:0:0:0:1]",
            "http://[::0001]",
            "http://[2001:db8:0:0:1::1]",
            "http://[::ffff:1.2.3.4]",
            "https://é.com",
            " https://example.com",
        ] {
            assert!(check_origin(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn segments_and_cookies() {
        for ok in ["media", "a.b", "~A-1_"] {
            assert!(is_segment(ok), "{ok}");
        }
        for bad in ["", ".", "..", "a/b", "/a", "a b", "é", "a%20b"] {
            assert!(!is_segment(bad), "{bad}");
        }

        for ok in ["moxyd_token", "__Host-a", "a.b"] {
            assert!(is_cookie_name(ok), "{ok}");
        }
        for bad in ["", "a b", "a=b", "a;b", "é", "a,b"] {
            assert!(!is_cookie_name(bad), "{bad}");
        }
    }
}
