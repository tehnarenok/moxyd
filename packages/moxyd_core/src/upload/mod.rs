//! Storing an upload. `_meta` always comes last, and right before it the write
//! token is marked as used.

mod files;
mod images;
mod input;
mod once;
mod tiff;

use std::{
    sync::Arc,
    time::{Duration, Instant},
};

use bytes::Bytes;
use moxyd_auth::UploadPath;
use moxyd_image::OutputFormat;
use moxyd_storage::{BoxError, ObjectId, Part, TokenName};
use moxyd_types::{metric, metrics::millis};
use serde::{Serialize, Serializer};
use tracing::{Span, debug, field::display, info};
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
    /// `None` if it is one image.
    pub tiles: Option<TilesInfo>,
}

/// What a viewer has to know about the tiles of an image.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct TilesInfo {
    /// Side of a tile.
    pub size: u32,
    /// The largest level.
    pub max_zoom: u32,
    /// Of the largest level.
    pub width: u32,
    pub height: u32,
}

/// Without the name.
impl Serialize for UploadedVariant {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        #[derive(Serialize)]
        struct Json {
            formats: Vec<&'static str>,
            #[serde(skip_serializing_if = "Option::is_none")]
            tiles: Option<TilesInfo>,
        }

        let json = Json {
            formats: self.formats.iter().map(|format| format.name()).collect(),
            tiles: self.tiles,
        };
        json.serialize(serializer)
    }
}

impl UploadedVariant {
    pub(crate) fn to_json(&self) -> Bytes {
        serde_json::to_vec(self)
            .expect("only strings and numbers")
            .into()
    }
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
        let begin = Instant::now();
        let result = match &token {
            Some(token) => self.upload_once(&path, &rules, token, size, input).await,
            None => self.store_upload(&path, &rules, None, size, input).await,
        };
        report(&path, &result, begin.elapsed());
        result
    }

    async fn upload_once(
        self: &Arc<Self>,
        path: &UploadPath,
        rules: &UploadRules,
        token: &TokenName,
        size: Option<u64>,
        input: Input,
    ) -> Result<Uploaded> {
        let unread = input.limits();
        let _claim = self.claims.claim(token)?;
        if let Some(uploaded) = self.answer_of(path, rules, token, unread).await? {
            return Ok(uploaded);
        }
        let result = self
            .store_upload(path, rules, Some(token), size, input)
            .await;
        match result {
            // Another process was faster. The own object is already removed.
            Err(Error::AlreadyUsed) => {
                let answer = self.answer_of(path, rules, token, unread).await?;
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
        Span::current().record("object", display(&object));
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

/// The end of every upload: in the log, in its span and in the metrics.
fn report(path: &UploadPath, result: &Result<Uploaded>, duration: Duration) {
    let (bucket, media) = (path.bucket.as_str(), path.media.name());
    let duration_ms = millis(duration);
    let name = match result {
        Ok(uploaded) => {
            let Uploaded {
                object,
                content_type,
                size,
                repeated,
                ..
            } = uploaded;
            match repeated {
                None => {
                    info!(%object, content_type, size, duration_ms, "stored an upload");
                    metric!(monotonic_counter.moxyd.upload.bytes = *size, bucket, media,);
                    "stored"
                }
                Some(_) => {
                    info!(%object, "an upload was repeated, nothing new is stored");
                    "repeated"
                }
            }
        }
        // Nobody may be there for a response, and then this is the only line.
        Err(err @ (Error::Input(_) | Error::Timeout)) => {
            info!(bucket, media, duration_ms, "{err}");
            "interrupted"
        }
        Err(Error::Busy) => "busy",
        // Already logged.
        Err(err) if err.is_logged() => "failed",
        Err(err) => {
            debug!(bucket, media, "an upload is refused: {err}");
            "refused"
        }
    };

    let span = Span::current();
    span.record("result", name);
    if name == "failed" {
        span.record("otel.status_code", "ERROR");
    }
    metric!(
        monotonic_counter.moxyd.upload.count = 1_u64,
        bucket,
        media,
        result = name,
    );
}
