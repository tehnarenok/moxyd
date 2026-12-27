//! Secrets, and the keys derived from them. See the root `SPEC.md`, section 6.

use std::{
    fmt,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use base64::{Engine, engine::general_purpose::STANDARD};
use hmac::{Hmac, KeyInit, Mac};
use sha2::Sha256;
use zeroize::Zeroizing;

use crate::error::{Error, Result};

const KEY_LEN: usize = 32;
const SECRET_PREFIX: &[u8] = b"moxyd1";
const MAX_KEY_ID_LEN: usize = 64;

pub(crate) const DAY_SECS: i64 = 86_400;

type KeyBytes = Zeroizing<[u8; KEY_LEN]>;

/// Shared by a backend and moxyd. Never signs anything itself. Wiped on drop
/// and hidden in `Debug`.
#[derive(Clone)]
pub struct Secret(KeyBytes);

impl Secret {
    pub fn generate() -> Result<Self> {
        let mut bytes = KeyBytes::default();
        getrandom::fill(bytes.as_mut_slice()).map_err(|_| Error::Random)?;
        Ok(Self(bytes))
    }

    /// 32 bytes in standard base64, as printed by `moxyd key generate`.
    pub fn from_base64(text: &str) -> Result<Self> {
        decode_key(text).map(Self)
    }

    /// For storing a new secret.
    pub fn to_base64(&self) -> Zeroizing<String> {
        Zeroizing::new(STANDARD.encode(self.0.as_slice()))
    }

    /// Key for one day and one purpose, to hand to a less trusted service.
    pub fn derive(&self, day: UnixDay, purpose: Purpose) -> DerivedKey {
        DerivedKey::from_day_key(&self.day_key(day), day, purpose)
    }

    /// For comparing two configs, not for checking what somebody has sent.
    pub fn is_same(&self, other: &Self) -> bool {
        self.0 == other.0
    }

    /// Both keys of a day.
    pub(crate) fn derive_all(&self, day: UnixDay) -> DayKeys {
        let day_key = self.day_key(day);
        DayKeys {
            token: DerivedKey::from_day_key(&day_key, day, Purpose::Token),
            url: DerivedKey::from_day_key(&day_key, day, Purpose::Url),
        }
    }

    /// Never repeats: the number counts all days since 1970-01-01, so it also
    /// tells the month and the year.
    fn day_key(&self, day: UnixDay) -> KeyBytes {
        let mut key = Zeroizing::new([0; SECRET_PREFIX.len() + KEY_LEN]);
        key[..SECRET_PREFIX.len()].copy_from_slice(SECRET_PREFIX);
        key[SECRET_PREFIX.len()..].copy_from_slice(self.0.as_slice());
        hmac(key.as_slice(), day.number().to_string().as_bytes())
    }
}

impl fmt::Debug for Secret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Secret(..)")
    }
}

#[cfg(feature = "serde")]
impl<'de> serde::Deserialize<'de> for Secret {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = Zeroizing::new(String::deserialize(deserializer)?);
        Self::from_base64(&text).map_err(serde::de::Error::custom)
    }
}

/// What a derived key signs.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Purpose {
    Token,
    Url,
}

impl Purpose {
    fn as_bytes(self) -> &'static [u8] {
        match self {
            Self::Token => b"token",
            Self::Url => b"url",
        }
    }
}

/// Signs for one day and one purpose. Wiped on drop and hidden in `Debug`.
#[derive(Clone)]
pub struct DerivedKey {
    day: UnixDay,
    purpose: Purpose,
    key: KeyBytes,
}

#[derive(Debug)]
pub(crate) struct DayKeys {
    pub token: DerivedKey,
    pub url: DerivedKey,
}

impl DerivedKey {
    /// The other end of [`to_base64`](Self::to_base64). UnixDay and purpose must be
    /// passed along with the key.
    pub fn from_base64(text: &str, day: UnixDay, purpose: Purpose) -> Result<Self> {
        let key = decode_key(text)?;
        Ok(Self { day, purpose, key })
    }

    pub fn to_base64(&self) -> Zeroizing<String> {
        Zeroizing::new(STANDARD.encode(self.key.as_slice()))
    }

    pub fn day(&self) -> UnixDay {
        self.day
    }

    pub fn purpose(&self) -> Purpose {
        self.purpose
    }

    fn from_day_key(day_key: &KeyBytes, day: UnixDay, purpose: Purpose) -> Self {
        Self {
            day,
            purpose,
            key: hmac(day_key.as_slice(), purpose.as_bytes()),
        }
    }

    pub(crate) fn sign(&self, message: &[u8]) -> [u8; 32] {
        *hmac(self.key.as_slice(), message)
    }

    /// In constant time.
    pub(crate) fn verify(&self, message: &[u8], signature: &[u8]) -> bool {
        mac(self.key.as_slice(), message)
            .verify_slice(signature)
            .is_ok()
    }
}

impl fmt::Debug for DerivedKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DerivedKey")
            .field("day", &self.day)
            .field("purpose", &self.purpose)
            .finish_non_exhaustive()
    }
}

/// A day in UTC, counted from 1970-01-01.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct UnixDay(u32);

impl UnixDay {
    /// `None` if the time is out of range.
    pub fn at(time: SystemTime) -> Option<Self> {
        Self::at_unix(unix_secs(time))
    }

    pub fn from_number(number: u32) -> Self {
        Self(number)
    }

    /// For example `20812` for 2026-12-25.
    pub fn number(self) -> u32 {
        self.0
    }

    pub(crate) fn at_unix(secs: i64) -> Option<Self> {
        u32::try_from(secs.div_euclid(DAY_SECS)).ok().map(Self)
    }
}

/// Rounded down, also before 1970.
pub(crate) fn unix_secs(time: SystemTime) -> i64 {
    let secs = |duration: Duration| i64::try_from(duration.as_secs()).unwrap_or(i64::MAX);

    match time.duration_since(UNIX_EPOCH) {
        Ok(after) => secs(after),
        Err(err) => {
            let before = err.duration();
            -secs(before) - i64::from(before.subsec_nanos() > 0)
        }
    }
}

/// Decimal, without a sign or leading zeros.
pub(crate) fn parse_unix(text: &str) -> Option<i64> {
    let digits = !text.is_empty() && text.bytes().all(|b| b.is_ascii_digit());
    if !digits || (text.len() > 1 && text.starts_with('0')) {
        return None;
    }
    text.parse().ok()
}

/// For errors. They do not quote an invalid id, because it could be a secret in
/// the wrong field.
pub(crate) const KEY_ID_RULE: &str = "it must match `[a-z0-9_-]{1,64}`";

/// `[a-z0-9_-]{1,64}`
pub(crate) fn is_key_id(s: &str) -> bool {
    (1..=MAX_KEY_ID_LEN).contains(&s.len())
        && s.bytes()
            .all(|b| matches!(b, b'a'..=b'z' | b'0'..=b'9' | b'_' | b'-'))
}

fn decode_key(text: &str) -> Result<KeyBytes> {
    // The decoder's own error quotes a byte of the key.
    let bytes = STANDARD
        .decode(text.trim())
        .map(Zeroizing::new)
        .map_err(|_| Error::InvalidConfig("the key is not valid base64".into()))?;
    if bytes.len() != KEY_LEN {
        return Err(Error::InvalidConfig(format!(
            "the key is not {KEY_LEN} bytes"
        )));
    }

    let mut key = KeyBytes::default();
    key.copy_from_slice(&bytes);
    Ok(key)
}

fn mac(key: &[u8], message: &[u8]) -> Hmac<Sha256> {
    Hmac::new_from_slice(key)
        .expect("HMAC takes a key of any length")
        .chain_update(message)
}

fn hmac(key: &[u8], message: &[u8]) -> KeyBytes {
    Zeroizing::new(mac(key, message).finalize().into_bytes().into())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hex(bytes: &[u8]) -> String {
        bytes.iter().map(|byte| format!("{byte:02x}")).collect()
    }

    #[test]
    fn derivation_vectors() {
        let secret = Secret(Zeroizing::new(std::array::from_fn(|i| i as u8)));
        let day = UnixDay::from_number(20812);

        assert_eq!(
            hex(secret.day_key(day).as_slice()),
            "a5daa3565ab1a06613913f4e59e797c7d1fe52ccdd78e50b177a9a0cef5bcaf0"
        );
        assert_eq!(
            hex(secret.derive(day, Purpose::Token).key.as_slice()),
            "734581795a78a08a9754ccc6a24daed894dc4401b46b716f2844ae2a0428bc42"
        );
        assert_eq!(
            hex(secret.derive(day, Purpose::Url).key.as_slice()),
            "3722944ea08d296cc69f10d5eaf607d0a426f302146d015c3e9a93d0fb813877"
        );
    }

    #[test]
    fn days() {
        for (secs, number) in [
            (0, 0),
            (86_399, 0),
            (86_400, 1),
            (1_798_189_200, 20_812),
            (i64::from(u32::MAX) * DAY_SECS, u32::MAX),
        ] {
            let day = UnixDay::at_unix(secs).unwrap();
            assert_eq!(day.number(), number);
            assert_eq!(UnixDay::from_number(number), day);
        }
        for secs in [-1, i64::MIN, (i64::from(u32::MAX) + 1) * DAY_SECS, i64::MAX] {
            assert_eq!(UnixDay::at_unix(secs), None, "{secs}");
        }
    }

    #[test]
    fn keys_do_not_repeat() {
        let secret = Secret(Zeroizing::new([1; KEY_LEN]));
        // 25 December 2026, 25 January 2027 and 25 December 2027.
        for (number, start) in [
            (20_812, "80edd13605e4"),
            (20_843, "2c770755d5f9"),
            (21_177, "cf4cf295bb17"),
        ] {
            let key = secret.day_key(UnixDay::from_number(number));
            assert!(hex(key.as_slice()).starts_with(start), "{number}");
        }
    }

    #[test]
    fn times_as_text() {
        assert_eq!(parse_unix("0"), Some(0));
        assert_eq!(parse_unix("1798189200"), Some(1_798_189_200));
        for text in [
            "",
            "+1",
            "-1",
            "01",
            "00",
            "1.0",
            " 1",
            "1e3",
            "99999999999999999999",
        ] {
            assert_eq!(parse_unix(text), None, "{text}");
        }
    }

    #[test]
    fn time_is_rounded_down() {
        let half = Duration::from_millis(500);
        assert_eq!(unix_secs(UNIX_EPOCH + half), 0);
        assert_eq!(unix_secs(UNIX_EPOCH - half), -1);
        assert_eq!(unix_secs(UNIX_EPOCH - Duration::from_secs(1)), -1);
    }

    #[test]
    fn key_ids() {
        for ok in ["a", "backend-1", "1_a", &"a".repeat(64)] {
            assert!(is_key_id(ok), "{ok}");
        }
        for bad in ["", "A", "a.b", "a b", "a\n", "é", &"a".repeat(65)] {
            assert!(!is_key_id(bad), "{bad:?}");
        }
    }
}
