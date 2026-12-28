use std::time::Duration;

/// Top-level folder with all objects.
pub const DATA_DIR: &str = "moxyd_data";
/// Unfinished writes of the filesystem backend. Inside the storage root, so
/// that the final rename stays on one volume.
pub const TMP_DIR: &str = "moxyd_tmp";

/// One file per encryption key, to notice a wrong one.
pub const KEYS_DIR: &str = "moxyd_keys";
/// One file per used write token, in folders by the day of expiry.
pub const USED_DIR: &str = "moxyd_used";

/// In the place of a tenant, for objects without one. Not a valid name.
pub const DEFAULT_TENANT: &str = "_default";
pub const NO_VALUE: &str = "_";
pub const FILES_DIR: &str = "_files";
pub const IMAGES_DIR: &str = "_images";
pub const META_FILE: &str = "_meta";

/// The smallest that S3 allows, because every upload holds one part in memory.
/// S3 allows 10 000 parts, so one file can take up to about 48 GiB.
pub const S3_PART_SIZE: usize = 5 * 1024 * 1024;
pub const FS_PART_SIZE: usize = 1024 * 1024;
/// Used when the config has no region. S3-compatible servers accept it.
pub const DEFAULT_REGION: &str = "us-east-1";

/// Limit of one S3 `stat`, per attempt.
pub const S3_STAT_TIMEOUT: Duration = Duration::from_secs(10);
/// How long the first request of a read may take until the answer starts. Short,
/// because the attempts with `stat` come after it, and together they have to stay
/// below the usual limits of a reverse proxy.
pub const S3_ANSWER_TIMEOUT: Duration = Duration::from_secs(5);
/// Limit of any other S3 call, per attempt. Long enough for one part on a slow
/// link.
pub const S3_IO_TIMEOUT: Duration = Duration::from_secs(60);
/// Limit of `Storage::check` with all its retries.
pub const CHECK_TIMEOUT: Duration = Duration::from_secs(15);

/// How often to look at a file in `KEYS_DIR` that another process may be
/// writing at this moment.
pub const UNFINISHED_ATTEMPTS: usize = 10;
pub const UNFINISHED_DELAY: Duration = Duration::from_millis(100);

/// Attempts of a read whose file is replaced in the middle of it.
pub const READ_ATTEMPTS: usize = 3;
