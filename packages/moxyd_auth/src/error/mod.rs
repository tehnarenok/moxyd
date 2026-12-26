pub type Result<T, E = Error> = std::result::Result<T, E>;

/// Never holds a secret, a token or a signature. Key ids are checked before
/// they get here, so they are safe to log.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum Error {
    /// Bad secret, key id, `public_url` or issuer settings.
    #[error("invalid auth config: {0}")]
    InvalidConfig(String),
    /// The system gave no random bytes. Only returned by `Secret::generate`.
    #[error("no random bytes from the system")]
    Random,

    /// Bad grant, object or lifetime.
    #[error("cannot issue access: {0}")]
    InvalidRequest(&'static str),
    #[error("the token has {len} characters and does not fit into a cookie, the limit is {limit}")]
    TooLarge { len: usize, limit: usize },
    #[error("the derived key belongs to another day or purpose")]
    WrongKey,

    #[error("not a URL of a moxyd object")]
    NotMoxyd,
    #[error("the URL points to another {field}")]
    Mismatch { field: &'static str },

    /// Not a token, or broken parameters of a signed URL.
    #[error("malformed: {0}")]
    Malformed(&'static str),
    /// Written by a newer SDK.
    #[error("unsupported token version {version}")]
    UnsupportedVersion { version: i64 },
    #[error("unknown key {key_id:?}")]
    UnknownKey { key_id: String },
    #[error("wrong signature, key {key_id:?}")]
    BadSignature { key_id: String },
    #[error("expired, key {key_id:?}")]
    Expired { key_id: String },
    /// From the future, or too long.
    #[error("invalid lifetime, key {key_id:?}: {reason}")]
    InvalidLifetime { key_id: String, reason: String },
    /// For example a read token where a write token is needed.
    #[error("wrong kind of token, key {key_id:?}")]
    WrongKind { key_id: String },
}
