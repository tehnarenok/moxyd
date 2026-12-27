use std::sync::Arc;

pub type BoxError = Box<dyn std::error::Error + Send + Sync>;
pub type Result<T, E = Error> = std::result::Result<T, E>;

/// Can be cloned, because everyone who waits for a variant gets the same one.
type Source = Arc<dyn std::error::Error + Send + Sync>;

/// Not `non_exhaustive`: `moxyd_proxy` must not compile without a status for a
/// new error.
#[derive(Clone, Debug, thiserror::Error)]
pub enum Error {
    /// Only returned by `Core::new`.
    #[error("invalid config: {0}")]
    InvalidConfig(String),
    #[error("bad request: {0}")]
    BadRequest(&'static str),
    /// The reason is for the log, never for the client. `None` if there were no
    /// credentials at all.
    #[error("no valid credentials")]
    Unauthorized(#[source] Option<moxyd_auth::Error>),
    /// The credentials are valid, but not for this.
    #[error("access denied")]
    Forbidden,
    /// Unknown, expired or missing. Never says which.
    #[error("not found")]
    NotFound,
    /// Size or pixels above the limit.
    #[error("too large")]
    TooLarge,
    #[error("this type is not allowed")]
    TypeNotAllowed,
    #[error("invalid image")]
    InvalidImage(#[source] Source),
    #[error("range starts beyond the end of the file, size is {size}")]
    RangeNotSatisfiable { size: u64 },
    /// The write token works only once, and the upload that used it has left
    /// nothing to answer with.
    #[error("the token was already used")]
    AlreadyUsed,
    /// The client was too slow.
    #[error("the upload took too long")]
    Timeout,
    /// The body of the client failed, usually because it went away.
    #[error("the upload was interrupted")]
    Input(#[source] Source),
    /// Memory or the image queue is full, an upload with the same token is
    /// running, or `shutdown` was called.
    #[error("too busy")]
    Busy,
    /// Already logged, the client gets no details.
    #[error("encoding failed")]
    Encode(#[source] Source),
    /// The storage failed, or a file is damaged. Already logged.
    #[error("the storage failed")]
    Storage(#[source] Source),
}

impl Error {
    /// `Busy`, because of a setting. Whoever runs moxyd can raise it.
    pub(crate) fn busy(limit: &'static str) -> Self {
        tracing::warn!(limit, "too busy");
        Self::Busy
    }

    pub(crate) fn input(source: BoxError) -> Self {
        Self::Input(source.into())
    }

    /// Whether it was logged where it happened.
    pub(crate) fn is_logged(&self) -> bool {
        matches!(self, Self::Storage(_) | Self::Encode(_))
    }
}

impl From<moxyd_image::Error> for Error {
    fn from(err: moxyd_image::Error) -> Self {
        use moxyd_image::Error as Image;

        match err {
            Image::InvalidConfig(reason) => Self::InvalidConfig(reason),
            Image::UnsupportedFormat => Self::TypeNotAllowed,
            Image::TooLarge(_) => Self::TooLarge,
            Image::Busy => Self::Busy,
            Image::Input(source) => Self::input(source),
            // Logged by the caller, who knows the object.
            Image::Encode(source) => Self::Encode(source.into()),
            err => Self::InvalidImage(Arc::new(err)),
        }
    }
}
