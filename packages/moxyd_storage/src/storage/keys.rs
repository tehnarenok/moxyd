//! One small file per storage and key id, which only the right key can open.
//! See the root `SPEC.md`, section 8.

use tokio::time::sleep;
use tracing::{info, warn};

use super::backend::Backend;
use crate::{
    constants::{KEYS_DIR, UNFINISHED_ATTEMPTS, UNFINISHED_DELAY},
    crypto::{KeyCheck, Keyring},
    error::{Error, Result},
    path::join,
};

/// Fails if a key is not the one that this storage was used with. With `create`,
/// files that are missing are written.
pub async fn check(name: &str, backend: &Backend, keys: &Keyring, create: bool) -> Result<()> {
    for id in keys.ids() {
        check_key(name, backend, keys, id, create)
            .await
            .map_err(|err| match err {
                Error::Backend(source) => Error::Unavailable {
                    storage: name.into(),
                    source,
                },
                Error::Corrupted(_) => Error::WrongEncryptionKey {
                    storage: name.into(),
                    key_id: id,
                },
                err => err,
            })?;
    }
    Ok(())
}

async fn check_key(
    storage: &str,
    backend: &Backend,
    keys: &Keyring,
    id: u32,
    create: bool,
) -> Result<()> {
    let path = join([backend.prefix.as_str(), KEYS_DIR, &id.to_string()]);
    let mut attempt = 1;
    loop {
        // Read again after writing: another process may have been faster.
        match backend.read_small(&path).await? {
            Some(file) => match keys.open_check(id, &file)? {
                KeyCheck::Fits => return Ok(()),
                KeyCheck::Unfinished if attempt < UNFINISHED_ATTEMPTS => {
                    attempt += 1;
                    sleep(UNFINISHED_DELAY).await;
                }
                // Left behind by a crash.
                KeyCheck::Unfinished if create => {
                    warn!(
                        storage,
                        key_id = id,
                        "the check of the encryption key was not finished, writing it again"
                    );
                    backend.replace(&path, keys.new_check(id)?).await?;
                }
                KeyCheck::Unfinished => return Ok(()),
            },
            None if create => {
                // From now on, another key with this id is refused.
                if backend.create_new(&path, keys.new_check(id)?).await? {
                    info!(
                        storage,
                        key_id = id,
                        "a new encryption key for this storage"
                    );
                }
            }
            None => return Ok(()),
        }
    }
}
