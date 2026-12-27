use std::time::Duration;

/// Top-level folder with all objects.
pub const DATA_DIR: &str = "moxyd_data";
/// Unfinished writes of the filesystem backend. Inside the storage root, so
/// that the final rename stays on one volume.
pub const TMP_DIR: &str = "moxyd_tmp";

/// In the place of a tenant, for objects without one. Not a valid name.
pub const DEFAULT_TENANT: &str = "_default";
pub const NO_VALUE: &str = "_";
pub const FILES_DIR: &str = "_files";
pub const IMAGES_DIR: &str = "_images";
pub const META_FILE: &str = "_meta";

/// S3 allows 10 000 parts, so one file can take up to about 78 GiB.
pub const S3_PART_SIZE: usize = 8 * 1024 * 1024;
pub const FS_PART_SIZE: usize = 1024 * 1024;
/// Used when the config has no region. S3-compatible servers accept it.
pub const DEFAULT_REGION: &str = "us-east-1";

/// Limit of one S3 `stat`, per attempt.
pub const S3_STAT_TIMEOUT: Duration = Duration::from_secs(10);
/// Limit of any other S3 call, per attempt. Long enough for one part on a slow
/// link.
pub const S3_IO_TIMEOUT: Duration = Duration::from_secs(60);
/// Limit of `Storage::check` with all its retries.
pub const CHECK_TIMEOUT: Duration = Duration::from_secs(15);

/// Attempts of a read whose file is replaced in the middle of it.
pub const READ_ATTEMPTS: usize = 3;
