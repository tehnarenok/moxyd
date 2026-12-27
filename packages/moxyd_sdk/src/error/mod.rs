use std::time::Duration;

use moxyd_auth::Op;

pub type BoxError = Box<dyn std::error::Error + Send + Sync>;
pub type Result<T, E = Error> = std::result::Result<T, E>;

/// Never contains a token, a signature or the secret.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum Error {
    /// Config, secret, `endpoint` or `cookie_domain`.
    #[error("invalid config: {0}")]
    InvalidConfig(String),
    /// Not in the config: a mistake in the code, or the config is old.
    #[error("{0}")]
    UnknownPlace(String),
    /// The rules of moxyd do not allow this to the backend.
    #[error("the rules of moxyd do not allow `{}` for `{place}`", .op.name())]
    NotAllowed { op: Op, place: String },
    #[error("the lifetime is too long, at most {} s are allowed", .max.as_secs())]
    LifetimeTooLong { max: Duration },
    /// An argument that can never be right, such as a lifetime of zero.
    #[error("{0}")]
    InvalidArgument(&'static str),
    /// The value of a tenant does not match its pattern.
    #[error("the value is not a valid `{parameter}`")]
    InvalidValue { parameter: String },
    /// Not a URL or an id of moxyd.
    #[error("not an object of moxyd")]
    NotMoxyd,
    /// A URL of moxyd, but of another place.
    #[error("the object is in another place")]
    OtherPlace,
    #[error("too many places for one cookie")]
    CookieTooLarge,
    /// The browser would drop the cookie.
    #[error("{0}")]
    CookieDomain(String),
    /// Moxyd does not want this file.
    #[error("moxyd has refused the file: {0}")]
    Refused(Refusal),
    /// Moxyd has too much to do, or is stopping. Try again later.
    #[error("moxyd is too busy")]
    Busy,
    /// The stream of the backend failed. Holds the original error.
    #[error("the body of the upload failed")]
    Body(#[source] BoxError),
    /// Moxyd did not answer, or not as expected.
    #[error("the request to moxyd failed")]
    Request(#[source] BoxError),
    #[error("no random bytes from the system")]
    Random,
}

/// For a backend that passes it on.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("{message}")]
pub struct Refusal {
    /// Such as 415.
    pub status: u16,
    /// Stable, such as `type_not_allowed`.
    pub error: String,
    /// For people.
    pub message: String,
}

impl Error {
    /// Whether the input of a user is wrong, and not the backend.
    pub fn is_bad_input(&self) -> bool {
        matches!(self, Self::NotMoxyd | Self::OtherPlace | Self::Refused(_))
    }
}

impl From<moxyd_auth::Error> for Error {
    fn from(err: moxyd_auth::Error) -> Self {
        use moxyd_auth::Error as Auth;

        match err {
            Auth::Random => Self::Random,
            Auth::InvalidRequest(reason) => Self::InvalidArgument(reason),
            Auth::TooLarge { .. } => Self::CookieTooLarge,
            Auth::NotMoxyd => Self::NotMoxyd,
            Auth::Mismatch { .. } => Self::OtherPlace,
            Auth::InvalidConfig(reason) => Self::InvalidConfig(reason),
            // The others are only for verifying.
            err => Self::InvalidConfig(err.to_string()),
        }
    }
}
