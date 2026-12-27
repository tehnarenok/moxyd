use std::time::{Duration, SystemTime};

use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use moxyd_types::ObjectId;

use crate::{
    access::{Deletion, Grant, Upload, validate_area, validate_exact_area},
    error::{Error, Result},
    keys::{DAY_SECS, DerivedKey, KEY_ID_RULE, Purpose, Secret, UnixDay, is_key_id, unix_secs},
    token::{self, Once, Payload},
    url::{Form, ObjectUrl, SignedParams, signed_exists, signed_text, validate_object},
};

/// Browsers limit a cookie to 4096 bytes, with its name and attributes.
const MAX_READ_TOKEN_LEN: usize = 3800;
const DEFAULT_URL_STEP: i64 = 3600;

/// Issues access offline.
///
/// It does not know the maximum lifetimes, only the proxy checks them.
#[derive(Clone, Debug)]
pub struct Signer {
    key_id: String,
    key: Key,
    url_step: i64,
}

#[derive(Clone, Debug)]
enum Key {
    Secret(Secret),
    Derived(DerivedKey),
}

impl Signer {
    pub fn new(key_id: &str, secret: Secret) -> Result<Self> {
        Self::with_key(key_id, Key::Secret(secret))
    }

    /// Works only for the day and the purpose of the key, otherwise the methods
    /// return `WrongKey`.
    pub fn from_derived(key_id: &str, key: DerivedKey) -> Result<Self> {
        Self::with_key(key_id, Key::Derived(key))
    }

    fn with_key(key_id: &str, key: Key) -> Result<Self> {
        if !is_key_id(key_id) {
            return Err(Error::InvalidConfig(format!(
                "invalid key id, {KEY_ID_RULE}"
            )));
        }
        Ok(Self {
            key_id: key_id.into(),
            key,
            url_step: DEFAULT_URL_STEP,
        })
    }

    /// How long `sign_url` returns the same URL, one hour by default. Must be
    /// whole seconds and divide 24 hours.
    pub fn with_url_step(mut self, step: Duration) -> Result<Self> {
        self.url_step = i64::try_from(step.as_secs())
            .ok()
            .filter(|&secs| step.subsec_nanos() == 0 && secs > 0 && DAY_SECS % secs == 0)
            .ok_or_else(|| Error::InvalidConfig("the URL step must divide 24 hours".into()))?;
        Ok(self)
    }

    /// Read access to everything in `grants`.
    pub fn read_token(
        &self,
        grants: &[Grant],
        lifetime: Duration,
        now: SystemTime,
    ) -> Result<String> {
        if grants.is_empty() {
            return Err(Error::InvalidRequest("no grants"));
        }
        for grant in grants {
            validate_area(&grant.bucket, &grant.scope)?;
        }

        let token = self.token(&Payload::Read(grants.into()), lifetime, now)?;
        if token.len() > MAX_READ_TOKEN_LEN {
            return Err(Error::TooLarge {
                len: token.len(),
                limit: MAX_READ_TOKEN_LEN,
            });
        }
        Ok(token)
    }

    /// For one upload. Repeating the request with the same token gives the same
    /// answer and stores nothing again. The issuer needs `Op::Write`.
    pub fn write_token(
        &self,
        upload: &Upload,
        lifetime: Duration,
        now: SystemTime,
    ) -> Result<String> {
        self.any_write_token(upload, Some(Once::generate()?), lifetime, now)
    }

    /// For any number of uploads until it expires, for scripts and imports. The
    /// issuer needs `Op::WriteMany`.
    pub fn reusable_write_token(
        &self,
        upload: &Upload,
        lifetime: Duration,
        now: SystemTime,
    ) -> Result<String> {
        self.any_write_token(upload, None, lifetime, now)
    }

    fn any_write_token(
        &self,
        upload: &Upload,
        once: Option<Once>,
        lifetime: Duration,
        now: SystemTime,
    ) -> Result<String> {
        validate_exact_area(&upload.bucket, &upload.scope)?;
        if upload.max_size == Some(0) {
            return Err(Error::InvalidRequest("`max_size` is 0"));
        }
        self.token(&Payload::Write(upload.clone(), once), lifetime, now)
    }

    pub fn delete_token(
        &self,
        area: &Deletion,
        lifetime: Duration,
        now: SystemTime,
    ) -> Result<String> {
        validate_exact_area(&area.bucket, &area.scope)?;
        self.token(&Payload::Delete(area.clone()), lifetime, now)
    }

    /// Read access to one URL, or to all variants if it is a template. Returns
    /// the URL with query parameters.
    ///
    /// Repeated calls return the same URL, so that browsers can cache it. It
    /// lives at least `lifetime` and at most one step longer.
    pub fn sign_url(&self, url: &ObjectUrl, lifetime: Duration, now: SystemTime) -> Result<String> {
        let now = unix_secs(now);
        let issued_at = now - now.rem_euclid(self.url_step);
        let expires_at = expiry(issued_at, lifetime)?
            .checked_add(self.url_step)
            .ok_or(TOO_LONG)?;

        let (iat, exp) = (issued_at.to_string(), expires_at.to_string());
        let key = self.derived(day(issued_at)?, Purpose::Url)?;
        let name = url.path().signed_name(url.is_template());
        let message = signed_text(url.object(), name, &self.key_id, &iat, &exp);
        let sig = URL_SAFE_NO_PAD.encode(key.sign(message.as_bytes()));

        let params = SignedParams {
            form: match url.is_template() {
                true => Form::Variants,
                false => Form::Name,
            },
            key: &self.key_id,
            iat: &iat,
            exp: &exp,
            sig: &sig,
        };
        Ok(format!("{}?{params}", url.as_str()))
    }

    /// Query parameters for asking whether an object exists, to be added to a URL
    /// without a name after a `?`. They give no access to the content.
    ///
    /// Not rounded, because nobody caches the answer.
    pub fn sign_exists(
        &self,
        object: &ObjectId,
        lifetime: Duration,
        now: SystemTime,
    ) -> Result<String> {
        validate_object(object)?;
        let issued_at = unix_secs(now);
        let expires_at = expiry(issued_at, lifetime)?;

        let (iat, exp) = (issued_at.to_string(), expires_at.to_string());
        let key = self.derived(day(issued_at)?, Purpose::Url)?;
        let message = signed_exists(object, &self.key_id, &iat, &exp);
        let params = SignedParams {
            form: Form::Exists,
            key: &self.key_id,
            iat: &iat,
            exp: &exp,
            sig: &URL_SAFE_NO_PAD.encode(key.sign(message.as_bytes())),
        };
        Ok(params.to_string())
    }

    fn token(&self, payload: &Payload, lifetime: Duration, now: SystemTime) -> Result<String> {
        let issued_at = unix_secs(now);
        let expires_at = expiry(issued_at, lifetime)?;
        let key = self.derived(day(issued_at)?, Purpose::Token)?;

        Ok(token::encode(
            &self.key_id,
            issued_at,
            expires_at,
            payload,
            &key,
        ))
    }

    fn derived(&self, day: UnixDay, purpose: Purpose) -> Result<DerivedKey> {
        match &self.key {
            Key::Secret(secret) => Ok(secret.derive(day, purpose)),
            Key::Derived(key) if key.day() == day && key.purpose() == purpose => Ok(key.clone()),
            Key::Derived(_) => Err(Error::WrongKey),
        }
    }
}

const TOO_LONG: Error = Error::InvalidRequest("the lifetime is too long");

fn day(issued_at: i64) -> Result<UnixDay> {
    UnixDay::at_unix(issued_at).ok_or(Error::InvalidRequest("the current time is out of range"))
}

fn expiry(issued_at: i64, lifetime: Duration) -> Result<i64> {
    let lifetime = i64::try_from(lifetime.as_secs()).map_err(|_| TOO_LONG)?;
    if lifetime == 0 {
        return Err(Error::InvalidRequest("the lifetime is below one second"));
    }
    issued_at.checked_add(lifetime).ok_or(TOO_LONG)
}
