use std::{
    collections::{HashMap, hash_map::Entry},
    sync::{Arc, PoisonError, RwLock},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};

use moxyd_types::{MediaType, ObjectId};

use crate::{
    access::{Deletion, Grant, OnceToken, Target, Upload},
    config::{Issuer, Op},
    error::{Error, Result},
    keys::{DAY_SECS, DayKeys, KEY_ID_RULE, Secret, UnixDay, is_key_id, parse_unix, unix_secs},
    token::{Payload, Unverified},
    url::{Form, ObjectPath, SignedParams, UrlName, signed_exists, signed_text, validate_object},
};

/// How far the clock of an issuer may be ahead.
const MAX_CLOCK_SKEW: i64 = 300;

/// Verifies tokens and signed URLs of all issuers.
///
/// An error means 401. The reason belongs into the log, not into the response.
/// Whether the verified access covers a request is a separate question, see
/// `allows` and `allowed` of the returned types: `false` means 403.
#[derive(Debug)]
pub struct Verifier {
    keys: HashMap<String, Key>,
}

#[derive(Debug)]
struct Key {
    id: String,
    secret: Secret,
    issuer: Arc<Issuer>,
    /// Bounded, because only days that can still be valid get here.
    days: RwLock<HashMap<UnixDay, Arc<DayKeys>>>,
}

/// What all kinds of access have in common.
#[derive(Clone, Debug)]
struct Verified {
    issuer: Arc<Issuer>,
    expires_at: SystemTime,
}

/// From a verified read token.
#[derive(Clone, Debug)]
pub struct ReadAccess {
    verified: Verified,
    grants: Vec<Grant>,
}

/// From a verified write token.
#[derive(Clone, Debug)]
pub struct WriteAccess {
    verified: Verified,
    upload: Upload,
    once: Option<OnceToken>,
}

/// From a verified delete token.
#[derive(Clone, Debug)]
pub struct DeleteAccess {
    verified: Verified,
    area: Deletion,
}

/// From a verified signed URL. Gives access only to the path that was verified,
/// and only for reading.
#[derive(Clone, Debug)]
pub struct UrlAccess {
    verified: Verified,
    path: ObjectPath,
}

/// From a verified signature with `for=exists`. Allows only to ask whether the
/// object that was verified exists.
#[derive(Clone, Debug)]
pub struct ExistsAccess {
    verified: Verified,
    object: ObjectId,
}

macro_rules! common_methods {
    ($($access:ty),*) => {$(
        impl $access {
            pub fn expires_at(&self) -> SystemTime {
                self.verified.expires_at
            }

            /// Name of the issuer, for logs.
            pub fn issuer(&self) -> &str {
                &self.verified.issuer.name
            }
        }
    )*};
}
common_methods!(
    ReadAccess,
    WriteAccess,
    DeleteAccess,
    UrlAccess,
    ExistsAccess
);

impl ReadAccess {
    /// Whether one grant of the token and one rule of the issuer cover the
    /// target.
    pub fn allows(&self, target: &Target) -> bool {
        let issuer = &self.verified.issuer;
        self.grants
            .iter()
            .any(|grant| issuer.allows_through(Op::Read, target, grant))
    }
}

impl WriteAccess {
    pub fn allows(&self, target: &Target, media: MediaType) -> bool {
        self.upload.media == media
            && self.upload.bucket == target.bucket
            && self.upload.scope.covers(target.tenant)
            && self.verified.issuer.allows(self.op(), target, false)
    }

    /// What the issuer needs for this token.
    fn op(&self) -> Op {
        match self.once {
            Some(_) => Op::Write,
            None => Op::WriteMany,
        }
    }

    /// The caller has to make sure that such a token is used only once. `None`
    /// if it can be used until it expires.
    pub fn once(&self) -> Option<OnceToken> {
        self.once
    }

    /// Can only lower the limit in the config. `None` if the token has none.
    pub fn max_size(&self) -> Option<u64> {
        self.upload.max_size
    }
}

impl DeleteAccess {
    pub fn allows(&self, target: &Target) -> bool {
        self.area.bucket == target.bucket
            && self.area.scope.covers(target.tenant)
            && self.verified.issuer.allows(Op::Delete, target, false)
    }
}

impl UrlAccess {
    /// Whether a rule of the issuer covers the object of the verified path.
    pub fn allowed(&self) -> bool {
        self.verified
            .issuer
            .allows(Op::ReadUrl, &self.path.target(), false)
    }
}

impl ExistsAccess {
    /// Whether a rule of the issuer covers the object. Who may upload there may
    /// also ask whether an upload exists.
    pub fn allowed(&self) -> bool {
        let target = Target::new(&self.object.bucket, self.object.tenant.as_ref());
        [Op::Read, Op::ReadUrl, Op::Write, Op::WriteMany]
            .into_iter()
            .any(|op| self.verified.issuer.allows(op, &target, false))
    }
}

impl Verifier {
    pub fn new(issuers: Vec<Issuer>) -> Result<Self> {
        let mut keys: HashMap<String, Key> = HashMap::new();

        for mut issuer in issuers {
            issuer.validate()?;
            // From here on, secrets are only in `Key`.
            let issuer_keys = std::mem::take(&mut issuer.keys);
            let issuer = Arc::new(issuer);

            for (i, key) in issuer_keys.into_iter().enumerate() {
                if !is_key_id(&key.id) {
                    return Err(Error::InvalidConfig(format!(
                        "issuer {:?}: key {} has an invalid id, {KEY_ID_RULE}",
                        issuer.name,
                        i + 1
                    )));
                }
                // Who knows the secret of one key could sign as the other.
                if let Some(other) = keys
                    .values()
                    .find(|other| other.id != key.id && other.secret.is_same(&key.secret))
                {
                    return Err(Error::InvalidConfig(format!(
                        "keys {:?} and {:?} have the same secret",
                        other.id, key.id
                    )));
                }
                match keys.entry(key.id) {
                    Entry::Occupied(entry) => {
                        return Err(Error::InvalidConfig(format!(
                            "key id {:?} is repeated",
                            entry.key()
                        )));
                    }
                    Entry::Vacant(entry) => {
                        let id = entry.key().clone();
                        entry.insert(Key {
                            id,
                            secret: key.secret,
                            issuer: issuer.clone(),
                            days: RwLock::default(),
                        });
                    }
                }
            }
        }

        Ok(Self { keys })
    }

    pub fn read_token(&self, token: &str, now: SystemTime) -> Result<ReadAccess> {
        match self.token(token, now)? {
            (_, verified, Payload::Read(grants)) => Ok(ReadAccess { verified, grants }),
            (key, ..) => Err(key.wrong_kind()),
        }
    }

    pub fn write_token(&self, token: &str, now: SystemTime) -> Result<WriteAccess> {
        match self.token(token, now)? {
            (_, verified, Payload::Write(upload, once)) => Ok(WriteAccess {
                once: match once {
                    Some(_) => Some(OnceToken {
                        day: unix_secs(verified.expires_at)
                            .div_euclid(DAY_SECS)
                            .unsigned_abs(),
                        hash: Unverified::parse(token)?.hash(),
                    }),
                    None => None,
                },
                verified,
                upload,
            }),
            (key, ..) => Err(key.wrong_kind()),
        }
    }

    pub fn delete_token(&self, token: &str, now: SystemTime) -> Result<DeleteAccess> {
        match self.token(token, now)? {
            (_, verified, Payload::Delete(area)) => Ok(DeleteAccess { verified, area }),
            (key, ..) => Err(key.wrong_kind()),
        }
    }

    /// `None` if the query has no `sig`: the URL is not signed. `query` has no
    /// `?`.
    pub fn signed_url(
        &self,
        path: &ObjectPath,
        query: &str,
        now: SystemTime,
    ) -> Option<Result<UrlAccess>> {
        let params = SignedParams::parse(query)?;
        Some(params.and_then(|params| self.signed_params(path, &params, now)))
    }

    /// The same for asking whether an object exists. Another signature, for a
    /// URL or for variants, is `Malformed` here.
    pub fn signed_exists(
        &self,
        object: &ObjectId,
        query: &str,
        now: SystemTime,
    ) -> Option<Result<ExistsAccess>> {
        let params = SignedParams::parse(query)?;
        Some(params.and_then(|params| {
            if validate_object(object).is_err() {
                return Err(Error::Malformed("not the path of a request"));
            }
            if params.form != Form::Exists {
                return Err(Error::Malformed("the signature is not `for=exists`"));
            }
            let text = signed_exists(object, params.key, params.iat, params.exp);
            Ok(ExistsAccess {
                verified: self.signature(&text, &params, now)?,
                object: object.clone(),
            })
        }))
    }

    fn signed_params(
        &self,
        path: &ObjectPath,
        params: &SignedParams,
        now: SystemTime,
    ) -> Result<UrlAccess> {
        // Otherwise a value with line breaks could move the fields of the signed
        // text and stand for another object.
        if path.validate().is_err() || path.name == UrlName::Template {
            return Err(Error::Malformed("not the path of a request"));
        }
        // Files have no variants, so this covers them too.
        let all_variants = match params.form {
            Form::Name => false,
            Form::Variants if path.name == UrlName::Orig => {
                return Err(Error::Malformed("`for=variants` does not cover originals"));
            }
            Form::Variants => true,
            Form::Exists => {
                return Err(Error::Malformed("`for=exists` does not cover the content"));
            }
        };
        let name = path.signed_name(all_variants);
        let text = signed_text(&path.object, name, params.key, params.iat, params.exp);
        Ok(UrlAccess {
            verified: self.signature(&text, params, now)?,
            path: path.clone(),
        })
    }

    fn signature(&self, text: &str, params: &SignedParams, now: SystemTime) -> Result<Verified> {
        let issued_at = parse_time(params.iat)?;
        let expires_at = parse_time(params.exp)?;
        let sig = URL_SAFE_NO_PAD
            .decode(params.sig)
            .map_err(|_| Error::Malformed("the signature is not base64url"))?;

        let now = unix_secs(now);
        let key = self.key(params.key)?;
        let day = key.check_day(issued_at, now)?;
        if !key.day_keys(day, now).url.verify(text.as_bytes(), &sig) {
            return Err(key.bad_signature());
        }

        let max = key.issuer.max_lifetime.read_url;
        key.check_times(issued_at, expires_at, max, now)
    }

    /// Everything except the kind of the token.
    fn token(&self, text: &str, now: SystemTime) -> Result<(&Key, Verified, Payload)> {
        let token = Unverified::parse(text)?;
        let now = unix_secs(now);
        let key = self.key(token.key_id)?;
        let day = key.check_day(token.issued_at, now)?;
        let payload = token
            .verify(&key.day_keys(day, now).token)
            .ok_or_else(|| key.bad_signature())??;

        // The limit of its own kind, so that a token in the wrong place is
        // reported as such.
        let max = &key.issuer.max_lifetime;
        let max = match &payload {
            Payload::Read(_) => max.read,
            Payload::Write(..) => max.write,
            Payload::Delete(_) => max.delete,
        };
        let verified = key.check_times(token.issued_at, token.expires_at, max, now)?;
        Ok((key, verified, payload))
    }

    fn key(&self, id: &str) -> Result<&Key> {
        // Otherwise anything from a request could get into the log.
        if !is_key_id(id) {
            return Err(Error::Malformed("invalid key id"));
        }
        self.keys
            .get(id)
            .ok_or_else(|| Error::UnknownKey { key_id: id.into() })
    }
}

impl Key {
    /// The day whose key signs. Runs before any key is derived, so made-up times
    /// cost nothing.
    fn check_day(&self, issued_at: i64, now: i64) -> Result<UnixDay> {
        let day = UnixDay::at_unix(issued_at)
            .ok_or_else(|| self.invalid_lifetime("the time is out of range"))?;
        if day < self.first_day(now) {
            return Err(Error::Expired {
                key_id: self.id.clone(),
            });
        }
        if i64::from(day.number()) > now.div_euclid(DAY_SECS) + 1 {
            return Err(self.invalid_lifetime("issued in the future"));
        }
        Ok(day)
    }

    /// Everything issued before this day has expired.
    fn first_day(&self, now: i64) -> UnixDay {
        let longest = secs(self.issuer.max_lifetime.longest());
        UnixDay::at_unix(now.saturating_sub(longest).max(0))
            .unwrap_or(UnixDay::from_number(u32::MAX))
    }

    fn check_times(
        &self,
        issued_at: i64,
        expires_at: i64,
        max: Duration,
        now: i64,
    ) -> Result<Verified> {
        if issued_at > now.saturating_add(MAX_CLOCK_SKEW) {
            return Err(self.invalid_lifetime("issued in the future"));
        }
        if issued_at >= expires_at {
            return Err(self.invalid_lifetime("it ends before it starts"));
        }
        // No overflow, because neither is negative.
        let lifetime = expires_at - issued_at;
        if lifetime > secs(max) {
            return Err(self.invalid_lifetime(format!(
                "issuer {:?} asked for {lifetime} s, the limit is {} s",
                self.issuer.name,
                max.as_secs()
            )));
        }
        if now >= expires_at {
            return Err(Error::Expired {
                key_id: self.id.clone(),
            });
        }

        let expires_at = UNIX_EPOCH
            .checked_add(Duration::from_secs(expires_at.unsigned_abs()))
            .ok_or_else(|| self.invalid_lifetime("the expiry is out of range"))?;
        Ok(Verified {
            issuer: self.issuer.clone(),
            expires_at,
        })
    }

    fn day_keys(&self, day: UnixDay, now: i64) -> Arc<DayKeys> {
        // The map is valid after any panic, so poisoning does not matter.
        let days = self.days.read().unwrap_or_else(PoisonError::into_inner);
        if let Some(keys) = days.get(&day) {
            return keys.clone();
        }
        drop(days);

        let keys = Arc::new(self.secret.derive_all(day));
        let first = self.first_day(now);
        let mut days = self.days.write().unwrap_or_else(PoisonError::into_inner);
        days.retain(|&day, _| day >= first);
        days.insert(day, keys.clone());
        keys
    }

    fn bad_signature(&self) -> Error {
        Error::BadSignature {
            key_id: self.id.clone(),
        }
    }

    fn wrong_kind(&self) -> Error {
        Error::WrongKind {
            key_id: self.id.clone(),
        }
    }

    fn invalid_lifetime(&self, reason: impl Into<String>) -> Error {
        Error::InvalidLifetime {
            key_id: self.id.clone(),
            reason: reason.into(),
        }
    }
}

fn secs(duration: Duration) -> i64 {
    i64::try_from(duration.as_secs()).unwrap_or(i64::MAX)
}

fn parse_time(text: &str) -> Result<i64> {
    parse_unix(text).ok_or(Error::Malformed("invalid `iat` or `exp`"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{IssuerKey, MaxLifetime};

    const NOW: i64 = 1_798_189_200;

    fn verifier(secret: &Secret) -> Verifier {
        Verifier::new(vec![Issuer {
            name: "app".into(),
            keys: vec![IssuerKey {
                id: "app-1".into(),
                secret: secret.clone(),
            }],
            max_lifetime: MaxLifetime::default(),
            allow: Vec::new(),
        }])
        .unwrap()
    }

    #[test]
    fn signed_but_unusual_contents() {
        let secret = Secret::generate().unwrap();
        let key = secret.derive_all(UnixDay::at_unix(NOW).unwrap()).token;
        let now = UNIX_EPOCH + Duration::from_secs(NOW.unsigned_abs());
        // Correctly signed, whatever the contents are.
        let check = |expires_at: i64, payload: &str| {
            let signed = format!("v1.app-1.{NOW}.{expires_at}.{payload}");
            let signature = URL_SAFE_NO_PAD.encode(key.sign(signed.as_bytes()));
            verifier(&secret)
                .read_token(&format!("{signed}.{signature}"), now)
                .map(|access| access.grants)
        };
        let json = |text: &str| URL_SAFE_NO_PAD.encode(text);
        let valid = json(r#"{"read":[["b","users"]]}"#);

        // Another SDK may write it with spaces.
        let other = json("{ \"read\": [ [\"b\", \"users\"] ] }\n");
        assert_ne!(other, valid);
        assert_eq!(check(NOW + 60, &other), check(NOW + 60, &valid));
        assert!(check(NOW + 60, &valid).is_ok());

        for payload in [
            "",
            "A",
            &json(""),
            &json("{}"),
            &json(r#"{"read":[]}"#),
            &json(r#"{"read":[["b",null]]}"#),
            &json(r#"{"write":{"to":["b","*"],"type":"files"}}"#),
        ] {
            let result = check(NOW + 60, payload);
            assert!(matches!(result, Err(Error::Malformed(_))), "{payload}");
        }

        // Ends before it starts, at once, or never.
        for expires_at in [0, NOW - 1, NOW, i64::MAX] {
            let result = check(expires_at, &valid);
            assert!(matches!(result, Err(Error::InvalidLifetime { .. })));
        }
    }

    #[test]
    fn day_cache_is_bounded() {
        let verifier = verifier(&Secret::generate().unwrap());
        let cached = || verifier.keys["app-1"].days.read().unwrap().len();

        // Forged tokens for every day around.
        let forge = |now: i64| {
            // The oldest come last, so that nothing removes them again.
            for offset in (-30..30).rev() {
                let issued_at = now + offset * DAY_SECS;
                let text = format!("v1.app-1.{issued_at}.{}.e30.AAAA", issued_at + 60);
                let now = UNIX_EPOCH + Duration::from_secs(now.unsigned_abs());
                assert!(verifier.read_token(&text, now).is_err());
            }
        };

        // 7 days back, today and tomorrow.
        forge(NOW);
        assert_eq!(cached(), 9);
        forge(NOW + 100 * DAY_SECS);
        assert_eq!(cached(), 9);
    }
}
