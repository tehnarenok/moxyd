pub type BoxError = Box<dyn std::error::Error + Send + Sync>;
pub type Result<T, E = Error> = std::result::Result<T, E>;

#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum Error {
    /// Invalid transformation or limits.
    #[error("invalid image config: {0}")]
    InvalidConfig(String),
    #[error("unsupported image format")]
    UnsupportedFormat,
    /// Too many pixels, too much memory, or a side above the limit.
    #[error("image is too large: {0}")]
    TooLarge(String),
    /// The file is damaged, or a codec panicked on it.
    #[error("invalid image")]
    InvalidImage(#[source] BoxError),
    /// The queue is full, or waiting took too long.
    #[error("too many images are being processed")]
    Busy,
    /// The caller's input stream failed. Holds the original error.
    #[error("input stream failed")]
    Input(#[source] BoxError),
    #[error("encoding failed")]
    Encode(#[source] BoxError),
}

impl Error {
    pub(crate) fn config(reason: impl Into<String>) -> Self {
        Self::InvalidConfig(reason.into())
    }

    /// For metrics.
    pub(crate) fn outcome(&self) -> &'static str {
        match self {
            Self::Busy => "busy",
            Self::UnsupportedFormat | Self::TooLarge(_) | Self::InvalidImage(_) => "refused",
            Self::InvalidConfig(_) | Self::Input(_) | Self::Encode(_) => "failed",
        }
    }

    pub(crate) fn invalid(reason: impl Into<BoxError>) -> Self {
        Self::InvalidImage(reason.into())
    }
}
