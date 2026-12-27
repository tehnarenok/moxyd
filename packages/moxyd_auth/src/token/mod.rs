//! The text of a token. See the root `SPEC.md`, section 6.
//!
//! ```text
//! v1.<key id>.<issued at>.<expires at>.<payload>.<signature>
//! ```

mod payload;

use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};

pub use self::payload::{Once, Payload};
use sha2::{Digest, Sha256};

use crate::{
    error::{Error, Result},
    keys::{DerivedKey, parse_unix},
};

const VERSION: u32 = 1;
const MAX_LEN: usize = 4096;

pub fn encode(
    key_id: &str,
    issued_at: i64,
    expires_at: i64,
    payload: &Payload,
    key: &DerivedKey,
) -> String {
    let payload = URL_SAFE_NO_PAD.encode(payload.to_json());
    let signed = format!("v{VERSION}.{key_id}.{issued_at}.{expires_at}.{payload}");
    let signature = URL_SAFE_NO_PAD.encode(key.sign(signed.as_bytes()));
    format!("{signed}.{signature}")
}

/// A token whose signature is not checked yet, so nothing in it can be trusted.
/// The payload can be read only through [`verify`](Self::verify).
pub struct Unverified<'a> {
    pub key_id: &'a str,
    pub issued_at: i64,
    pub expires_at: i64,
    /// Everything before the last dot, as received.
    signed: &'a str,
    payload: &'a str,
    signature: Vec<u8>,
}

impl<'a> Unverified<'a> {
    pub fn parse(text: &'a str) -> Result<Self> {
        if text.len() > MAX_LEN {
            return Err(Error::Malformed("the token is too long"));
        }
        let is_valid = |b: u8| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.');
        if !text.bytes().all(is_valid) {
            return Err(Error::Malformed("invalid character in the token"));
        }

        // First of all, because another version may change everything after it,
        // also the number of parts.
        let version = text.split('.').next().unwrap_or_default();
        match version.strip_prefix('v').and_then(parse_unix) {
            Some(version) if version == i64::from(VERSION) => {}
            Some(version) => return Err(Error::UnsupportedVersion { version }),
            None => return Err(Error::Malformed("the token has no version")),
        }

        let parts: Vec<&str> = text.split('.').collect();
        let [_, key_id, issued_at, expires_at, payload, signature] = parts[..] else {
            return Err(Error::Malformed("the token does not have 6 parts"));
        };
        let time = |text| parse_unix(text).ok_or(Error::Malformed("invalid time in the token"));

        Ok(Self {
            key_id,
            issued_at: time(issued_at)?,
            expires_at: time(expires_at)?,
            signed: &text[..text.len() - signature.len() - 1],
            payload,
            signature: URL_SAFE_NO_PAD
                .decode(signature)
                .map_err(|_| Error::Malformed("the signature is not base64url"))?,
        })
    }

    /// Names the token. Not of the signature too: there must be one name for what
    /// was signed.
    pub fn hash(&self) -> [u8; 32] {
        Sha256::digest(self.signed).into()
    }

    /// `None` if the signature is wrong. The payload is decoded only after it
    /// was checked.
    pub fn verify(&self, key: &DerivedKey) -> Option<Result<Payload>> {
        key.verify(self.signed.as_bytes(), &self.signature)
            .then(|| {
                URL_SAFE_NO_PAD
                    .decode(self.payload)
                    .ok()
                    .and_then(|json| Payload::from_json(&json))
                    .ok_or(Error::Malformed("invalid payload"))
            })
    }
}
