//! Write tokens that work once: which of them were used, and by which upload.

use std::{
    collections::HashSet,
    sync::{Mutex, MutexGuard, PoisonError},
    time::Duration,
};

use moxyd_auth::UploadPath;
use moxyd_image::ImageInfo;
use moxyd_storage::{ObjectId, Part, TokenName, TokenUse};
use tokio::time::sleep;
use tracing::{debug, warn};

use super::{MediaInfo, Unread, Uploaded};
use crate::{
    Inner,
    access::UploadRules,
    error::{Error, Result},
    meta::Meta,
    read::key,
    types,
};

/// How often to look for the answer of an upload that has used the token, but
/// has not finished yet. Only for uploads of other processes.
const ANSWER_ATTEMPTS: usize = 10;
const ANSWER_DELAY: Duration = Duration::from_millis(100);

/// Tokens of the uploads that are running in this process.
#[derive(Default)]
pub struct Claims(Mutex<HashSet<TokenName>>);

/// Removes the token again when it is dropped.
pub struct Claim<'a> {
    claims: &'a Claims,
    token: &'a TokenName,
}

impl Claims {
    /// `Busy` if an upload with this token is running.
    pub fn claim<'a>(&'a self, token: &'a TokenName) -> Result<Claim<'a>> {
        match self.lock().insert(token.clone()) {
            true => Ok(Claim {
                claims: self,
                token,
            }),
            false => {
                debug!("an upload with the same token is running");
                Err(Error::Busy)
            }
        }
    }

    fn lock(&self) -> MutexGuard<'_, HashSet<TokenName>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl Drop for Claim<'_> {
    fn drop(&mut self) {
        self.claims.lock().remove(self.token);
    }
}

impl Inner {
    /// The answer of the upload that has used this token, `None` if it is unused.
    /// `AlreadyUsed` if that upload has left no object at this place.
    pub(super) async fn answer_of(
        &self,
        path: &UploadPath,
        rules: &UploadRules,
        token: &TokenName,
        unread: Unread,
    ) -> Result<Option<Uploaded>> {
        for attempt in 1.. {
            match self.store.token_use(&path.bucket, token).await? {
                TokenUse::Unused => return Ok(None),
                TokenUse::Unknown => {}
                TokenUse::By(id) => {
                    let object = ObjectId {
                        bucket: path.bucket.clone(),
                        tenant: path.tenant.clone(),
                        media: path.media,
                        id,
                    };
                    match self.store.load_meta(&object).await {
                        Ok(meta) => return self.repeat(object, rules, &meta, unread).map(Some),
                        Err(Error::NotFound) => {}
                        Err(err) => return Err(err),
                    }
                }
            }
            if attempt == ANSWER_ATTEMPTS {
                break;
            }
            sleep(ANSWER_DELAY).await;
        }
        warn!(
            bucket = path.bucket,
            "a write token was used, but its upload has left no object"
        );
        Err(Error::AlreadyUsed)
    }

    /// The same as after the upload.
    fn repeat(
        &self,
        object: ObjectId,
        rules: &UploadRules,
        meta: &Meta,
        unread: Unread,
    ) -> Result<Uploaded> {
        let (serves_orig, info) = match rules {
            UploadRules::Files(_) => (true, MediaInfo::File),
            UploadRules::Images { images, serve_orig } => {
                let source: ImageInfo = meta.image().ok_or_else(|| self.not_an_image(&object))?;
                let info = MediaInfo::Image {
                    width: source.width,
                    height: source.height,
                    variants: self.list_variants(images, &source),
                };
                (*serve_orig, info)
            }
        };
        Ok(Uploaded {
            object,
            content_type: types::by_mime(&meta.content_type)
                .map_or(types::UNKNOWN, |file| file.mime),
            size: meta.size,
            serves_orig,
            info,
            repeated: Some(unread),
        })
    }

    /// The last steps of every upload, when everything else is stored: marks the
    /// token as used, and writes `_meta`. If this fails, the caller removes the
    /// object. `AlreadyUsed` if another upload with this token was faster.
    pub(super) async fn finish(
        &self,
        object: &ObjectId,
        meta: &Meta,
        token: Option<&TokenName>,
    ) -> Result<()> {
        let key = key(object, Part::Meta);
        if let Some(token) = token {
            let is_mine = self.store.in_time(&key, 0, self.use_token(object, token));
            if !is_mine.await? {
                return Err(Error::AlreadyUsed);
            }
        }
        self.store
            .in_time(&key, 0, self.write_meta(object, meta))
            .await
    }

    async fn use_token(&self, object: &ObjectId, token: &TokenName) -> Result<bool> {
        if self.store.use_token(object, token).await? {
            return Ok(true);
        }
        // It was this upload if only the answer of the storage was lost.
        let used = self.store.token_use(&object.bucket, token).await?;
        Ok(used == TokenUse::By(object.id))
    }
}
