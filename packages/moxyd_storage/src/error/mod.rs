use moxyd_types::InvalidField;
use opendal::ErrorKind;

pub type BoxError = Box<dyn std::error::Error + Send + Sync>;
pub type Result<T, E = Error> = std::result::Result<T, E>;

#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum Error {
    /// Only returned by `Storage::new`.
    #[error("invalid storage config: {0}")]
    InvalidConfig(String),
    #[error("invalid object key: {0}")]
    InvalidKey(&'static str),
    #[error("unknown bucket")]
    UnknownBucket,
    #[error("not found")]
    NotFound,
    #[error("range starts beyond the end of the file, size is {size}")]
    RangeNotSatisfiable { size: u64 },
    /// Only returned by `Storage::read_part`.
    #[error("the file was replaced since it was opened")]
    Replaced,
    /// Only returned by `Storage::check` and `Storage::prepare`.
    #[error("storage {storage:?} is not available")]
    Unavailable {
        storage: String,
        #[source]
        source: BoxError,
    },
    /// Bad header, impossible size or failed tag. A wrong master key under a
    /// known id looks the same.
    #[error("corrupted file: {0}")]
    Corrupted(&'static str),
    /// Written by a newer moxyd, or the version byte is damaged.
    #[error("unsupported encryption format version {version}")]
    UnsupportedVersion { version: u8 },
    /// Only returned by `Storage::check` and `Storage::prepare`.
    #[error(
        "storage {storage:?}: encryption key {key_id} is not the one that was used in this storage"
    )]
    WrongEncryptionKey { storage: String, key_id: u32 },
    #[error("encryption key {key_id} is not in the config")]
    UnknownEncryptionKey { key_id: u32 },
    #[error("unencrypted file in an encrypted bucket")]
    UnexpectedPlaintext,
    #[error("unencrypted content must not start with the encryption magic")]
    ReservedContent,
    /// The caller's input stream failed. Holds the original error.
    #[error("input stream failed")]
    Body(#[source] BoxError),
    #[error("storage backend failed")]
    Backend(#[source] BoxError),
}

impl Error {
    pub(crate) fn invalid_object(field: InvalidField) -> Self {
        Self::InvalidKey(match field {
            InvalidField::Bucket => "bucket",
            InvalidField::TenantName => "tenant name",
            InvalidField::TenantValue => "tenant value",
            InvalidField::Id => "id is not a UUIDv7",
        })
    }

    pub(crate) fn backend(err: opendal::Error) -> Self {
        match err.kind() {
            ErrorKind::NotFound => Self::NotFound,
            _ => Self::Backend(err.into()),
        }
    }

    /// The file no longer matches the version a read was pinned to.
    pub(crate) fn is_version_mismatch(&self) -> bool {
        self.opendal()
            .is_some_and(|err| err.kind() == ErrorKind::ConditionNotMatch)
    }

    /// The same call can succeed later.
    pub(crate) fn is_temporary(&self) -> bool {
        self.opendal().is_some_and(opendal::Error::is_temporary)
    }

    fn opendal(&self) -> Option<&opendal::Error> {
        match self {
            Self::Backend(err) => err.downcast_ref(),
            _ => None,
        }
    }
}
