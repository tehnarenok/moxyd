//! Storing an upload. `_meta` always comes last.

mod files;
mod images;
mod input;

use moxyd_auth::UploadPath;
use moxyd_image::OutputFormat;
use moxyd_storage::{BoxError, ObjectId, Part};
use uuid::Uuid;

pub use self::input::Input;
use crate::{Inner, access::UploadRules, error::Result, meta::Meta, read::key};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Uploaded {
    pub object: ObjectId,
    pub content_type: &'static str,
    /// In bytes.
    pub size: u64,
    /// Whether the original can be downloaded.
    pub serves_orig: bool,
    pub info: MediaInfo,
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
        &self,
        path: UploadPath,
        rules: UploadRules,
        size: Option<u64>,
        input: Input,
    ) -> Result<Uploaded> {
        let object = ObjectId {
            bucket: path.bucket,
            tenant: path.tenant,
            media: path.media,
            id: self.new_id(),
        };
        match rules {
            UploadRules::Files(files) => self.upload_file(object, &files, input).await,
            UploadRules::Images { images, serve_orig } => {
                self.upload_image(object, &images, serve_orig, size, input)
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
