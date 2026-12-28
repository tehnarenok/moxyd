//! What a new config means for a running installation. See `SPEC.md`, section 10.
//!
//! Every struct of both configs is taken apart without `..`, so a new setting does
//! not compile before somebody has decided what a change of it means.

mod buckets;
mod issuers;

use std::{
    collections::HashMap,
    fmt,
    path::{Path, PathBuf},
};

use moxyd_core::{CoreConfig, CoreLimits};
use moxyd_image::Limits;
use moxyd_proxy::ProxyConfig;
use moxyd_storage::{
    BackendConfig, EncryptionConfig, EncryptionKey, FsConfig, S3Config, StorageConfig,
};
use moxyd_types::units::format_size;

use crate::Config;

/// Sorted by its fields, errors first.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Change {
    pub level: Level,
    pub effect: Effect,
    /// Path of the setting, such as `buckets.family.ttl`.
    pub path: String,
    /// Never has a secret.
    pub message: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Level {
    /// Something that works now stops working for sure, or it cannot be taken
    /// back.
    Error,
    /// It depends on the data or the use, more is possible than before, or it only
    /// costs work.
    Warn,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Effect {
    /// Objects can no longer be read.
    Data,
    /// URLs, sessions or uploads stop working.
    Links,
    /// More can be seen or done than before.
    Access,
    /// Images are made again.
    Cost,
    /// Cannot be calculated, somebody has to look.
    Check,
}

impl fmt::Display for Level {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.pad(match self {
            Self::Error => "error",
            Self::Warn => "warn",
        })
    }
}

impl fmt::Display for Effect {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.pad(match self {
            Self::Data => "data",
            Self::Links => "links",
            Self::Access => "access",
            Self::Cost => "cost",
            Self::Check => "check",
        })
    }
}

#[derive(Default)]
struct Changes(Vec<Change>);

impl Changes {
    fn error(&mut self, effect: Effect, path: impl Into<String>, message: impl Into<String>) {
        self.add(Level::Error, effect, path, message);
    }

    fn warn(&mut self, effect: Effect, path: impl Into<String>, message: impl Into<String>) {
        self.add(Level::Warn, effect, path, message);
    }

    fn add(
        &mut self,
        level: Level,
        effect: Effect,
        path: impl Into<String>,
        message: impl Into<String>,
    ) {
        self.0.push(Change {
            level,
            effect,
            path: path.into(),
            message: message.into(),
        });
    }
}

impl Config {
    /// What changes for a running installation if `new` replaces this config.
    /// Sorted, empty if nothing does.
    pub fn changes(&self, new: &Self) -> Vec<Change> {
        let mut changes = Changes::default();
        core(&self.core, &new.core, &mut changes);
        proxy(&self.proxy, &new.proxy, &mut changes);
        issuers::sdk_configs(self, new, &mut changes);
        changes.0.sort();
        changes.0
    }
}

fn core(old: &CoreConfig, new: &CoreConfig, changes: &mut Changes) {
    let CoreConfig {
        storage: old_storage,
        image_limits: old_limits,
        issuers: old_issuers,
        limits,
        buckets: old_buckets,
    } = old;
    // Speed and memory. Nothing that works stops working.
    let CoreLimits {
        upload_memory: _,
        source_memory: _,
        file_uploads: _,
        variant_wait: _,
        max_waiting_variants: _,
        upload_idle_timeout: _,
        image_upload_timeout: _,
        image_storage_timeout: _,
    } = limits;

    storage(old_storage, &new.storage, changes);
    image_limits(old_limits, &new.image_limits, changes);
    issuers::issuers(old_issuers, new, changes);
    for (name, old) in old_buckets {
        let path = format!("buckets.{name}");
        match new.buckets.get(name) {
            Some(new) => buckets::core(old, new, &path, changes),
            None => changes.error(Effect::Data, path, "removed, its objects cannot be read"),
        }
    }
}

fn image_limits(old: &Limits, new: &Limits, changes: &mut Changes) {
    let Limits {
        max_jobs: _,
        max_job_threads: _,
        // Only as the default of `max_job_memory`.
        max_memory: _,
        max_job_memory: _,
        max_queue: _,
        queue_timeout: _,
    } = old;
    let (old, new) = (old.job_memory(), new.job_memory());
    if new < old {
        changes.warn(
            Effect::Check,
            "image_processing.max_job_memory",
            format!(
                "{} -> {}, large images can lose a format",
                format_size(old),
                format_size(new)
            ),
        );
    }
}

fn storage(old: &StorageConfig, new: &StorageConfig, changes: &mut Changes) {
    let StorageConfig {
        storages,
        encryption,
        buckets,
    } = old;
    for (name, old_bucket) in buckets {
        let Some(new_bucket) = new.buckets.get(name) else {
            continue;
        };
        // The constructor of `Storage` reports a name that does not exist.
        let old_place = storages.get(&old_bucket.storage).map(Location::new);
        let new_place = new.storages.get(&new_bucket.storage).map(Location::new);
        if old_place != new_place {
            changes.error(
                Effect::Data,
                format!("buckets.{name}.storage"),
                "another place, the objects stay in the old one",
            );
        }
        buckets::storage(old_bucket, new_bucket, &format!("buckets.{name}"), changes);
    }

    let new_keys = keys(new.encryption.as_ref());
    for (id, old_key) in keys(encryption.as_ref()) {
        let path = format!("encryption.keys.{id}");
        match new_keys.get(&id) {
            None => changes.error(
                Effect::Data,
                path,
                "removed, files that were encrypted with it cannot be read",
            ),
            Some(new_key) if !new_key.key.is_same(&old_key.key) => changes.error(
                Effect::Data,
                path,
                "another key under the same id, older files cannot be read",
            ),
            Some(_) => {}
        }
    }
}

fn keys(encryption: Option<&EncryptionConfig>) -> HashMap<u32, &EncryptionKey> {
    let Some(EncryptionConfig {
        // Only for new files, all others know their key.
        active_key: _,
        keys,
    }) = encryption
    else {
        return HashMap::new();
    };
    keys.iter().map(|key| (key.id, key)).collect()
}

/// Where the files are. Not how to get there: credentials may change.
#[derive(PartialEq)]
enum Location<'a> {
    S3 {
        endpoint: Option<&'a str>,
        bucket: &'a str,
        prefix: PathBuf,
    },
    Fs(PathBuf),
}

impl<'a> Location<'a> {
    fn new(config: &'a BackendConfig) -> Self {
        // Slashes around it have no meaning.
        let trimmed = |prefix: &'a Option<String>| {
            let prefix = prefix.as_deref().unwrap_or_default();
            Path::new(prefix.trim_matches('/')).components().collect()
        };
        match config {
            BackendConfig::S3(S3Config {
                endpoint,
                region: _,
                bucket,
                access_key: _,
                secret_key: _,
                prefix,
            }) => Self::S3 {
                endpoint: endpoint.as_deref().map(|url| url.trim_end_matches('/')),
                bucket,
                prefix: trimmed(prefix),
            },
            BackendConfig::Fs(FsConfig { path, prefix }) => {
                let prefix: PathBuf = trimmed(prefix);
                Self::Fs(path.join(prefix).components().collect())
            }
        }
    }
}

fn proxy(old: &ProxyConfig, new: &ProxyConfig, changes: &mut Changes) {
    let ProxyConfig {
        listen,
        cookie,
        // Every bucket has its own, with this one inherited.
        cors: _,
        response_idle_timeout: _,
        shutdown_timeout: _,
        buckets: old_buckets,
    } = old;
    if *listen != new.listen {
        changes.warn(
            Effect::Check,
            "server.listen",
            format!(
                "{listen} -> {}, the reverse proxy must change too",
                new.listen
            ),
        );
    }
    if *cookie != new.cookie {
        changes.error(
            Effect::Links,
            "server.cookie",
            "another name, cookies that browsers have are ignored",
        );
    }
    for (name, old) in old_buckets {
        if let Some(new) = new.buckets.get(name) {
            buckets::http(old, new, &format!("buckets.{name}"), changes);
        }
    }
}
