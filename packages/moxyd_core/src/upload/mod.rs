//! Storing an upload. `_meta` always comes last, and right before it the write
//! token is marked as used.

mod files;
mod images;
mod input;
mod once;

use std::{sync::Arc, time::Duration};

use moxyd_auth::UploadPath;
use moxyd_image::OutputFormat;
use moxyd_storage::{BoxError, ObjectId, Part, TokenName};
use uuid::Uuid;

pub use self::{input::Input, once::Claims};
use crate::{
    Inner,
    access::UploadRules,
    error::{Error, Result},
    meta::Meta,
    read::key,
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Uploaded {
    pub object: ObjectId,
    pub content_type: &'static str,
    /// In bytes.
    pub size: u64,
    /// Whether the original can be downloaded.
    pub serves_orig: bool,
    pub info: MediaInfo,
    /// Nothing was stored now: this is the answer of the first upload with the
    /// same token.
    pub repeated: Option<Unread>,
}

/// Limits for a body that was not needed. A browser looks at an answer only when
/// it has sent everything, so somebody has to read it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Unread {
    /// In bytes. Of the whole body.
    pub max_size: u64,
    /// Longest pause between two parts.
    pub idle_timeout: Duration,
}

/// What is known only for one kind of media.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum MediaInfo {
    File,
    Image {
        /// After EXIF orientation, like `height`.
        width: u32,
        height: u32,
        /// Sorted by name.
        variants: Vec<UploadedVariant>,
    },
}

/// A variant that can be requested. It does not have to exist yet.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UploadedVariant {
    pub name: String,
    /// In order of preference.
    pub formats: Vec<OutputFormat>,
}

impl Inner {
    /// The access is already checked. `size` is the announced one.
    pub async fn upload(
        self: &Arc<Self>,
        path: UploadPath,
        rules: UploadRules,
        token: Option<TokenName>,
        size: Option<u64>,
        input: Input,
    ) -> Result<Uploaded> {
        let Some(token) = &token else {
            return self.store_upload(&path, &rules, None, size, input).await;
        };

        let unread = input.limits();
        let _claim = self.claims.claim(token)?;
        if let Some(uploaded) = self.answer_of(&path, &rules, token, unread).await? {
            return Ok(uploaded);
        }
        let result = self
            .store_upload(&path, &rules, Some(token), size, input)
            .await;
        match result {
            // Another process was faster. The own object is already removed.
            Err(Error::AlreadyUsed) => {
                let answer = self.answer_of(&path, &rules, token, unread).await?;
                answer.ok_or(Error::AlreadyUsed)
            }
            result => result,
        }
    }

    async fn store_upload(
        self: &Arc<Self>,
        path: &UploadPath,
        rules: &UploadRules,
        token: Option<&TokenName>,
        size: Option<u64>,
        input: Input,
    ) -> Result<Uploaded> {
        let object = ObjectId {
            bucket: path.bucket.clone(),
            tenant: path.tenant.clone(),
            media: path.media,
            id: self.new_id(),
        };
        match rules {
            UploadRules::Files(files) => self.upload_file(object, files, token, input).await,
            UploadRules::Images { images, serve_orig } => {
                self.upload_image(object, images, *serve_orig, token, size, input)
                    .await
            }
        }
    }

    /// The only place that creates ids.
    fn new_id(&self) -> Uuid {
        let now = self.clock.now();
        let now = now
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default();
        let time = uuid::Timestamp::from_unix(uuid::NoContext, now.as_secs(), now.subsec_nanos());
        Uuid::new_v7(time)
    }

    async fn write_meta(&self, object: &ObjectId, meta: &Meta) -> Result<()> {
        let body = futures::stream::iter([Ok::<_, BoxError>(meta.to_json())]);
        self.store.write(&key(object, Part::Meta), body).await
    }
}
