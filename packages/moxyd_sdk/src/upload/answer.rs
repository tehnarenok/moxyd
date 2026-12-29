//! What moxyd says about an upload.

use std::collections::BTreeMap;

use moxyd_types::MediaType;
use reqwest::{Response, StatusCode};
use serde::{Deserialize, Serialize, Serializer, ser::Error as _};
use uuid::Uuid;

use super::Failure;
use crate::{
    Area, Object,
    error::{Error, Refusal},
    request::failed,
};

/// Far above every answer of moxyd. Something else could be at the `endpoint`.
const MAX_ANSWER: usize = 1 << 20;

/// `Serialize` gives the same JSON as moxyd, so a page needs no other code for a
/// file that goes through the backend.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct Uploaded {
    pub object: Object,
    /// Detected by moxyd.
    pub content_type: String,
    /// In bytes.
    pub size: u64,
    /// `None` for files.
    pub image: Option<UploadedImage>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct UploadedImage {
    pub width: u32,
    pub height: u32,
    /// Every variant of this image, by name.
    pub variants: BTreeMap<String, UploadedVariant>,
}

/// A variant that can be requested. It does not have to exist yet.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct UploadedVariant {
    /// In order of preference.
    pub formats: Vec<String>,
    /// `None` if it is one image.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tiles: Option<Tiles>,
}

/// What a viewer has to know about an image that is cut into tiles. The name of
/// one is `<variant>@<z>_<x>_<y>`, with `z` from 0 to `max_zoom`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct Tiles {
    /// Side of a tile.
    pub size: u32,
    /// The largest level.
    pub max_zoom: u32,
    /// Of the largest level.
    pub width: u32,
    pub height: u32,
}

/// URLs are not read, they are built from the id.
#[derive(Deserialize)]
struct Received {
    id: Uuid,
    content_type: String,
    size: u64,
    width: Option<u32>,
    height: Option<u32>,
    #[serde(default)]
    variants: BTreeMap<String, UploadedVariant>,
}

#[derive(Deserialize)]
struct Refused {
    error: String,
    message: String,
}

pub async fn read(
    area: &Area,
    media: MediaType,
    mut response: Response,
) -> Result<Uploaded, Failure> {
    let status = response.status();
    let mut body = Vec::new();
    // Broken here too: the file is stored, but nobody knows its id.
    let broken = |err| Failure::Broken(failed(err));
    while let Some(part) = response.chunk().await.map_err(broken)? {
        if body.len() + part.len() > MAX_ANSWER {
            return Err(Error::Request("the answer is too long".into()).into());
        }
        body.extend_from_slice(&part);
    }

    match status {
        StatusCode::OK | StatusCode::CREATED => Ok(uploaded(area, media, &body)?),
        _ => Err(refused(area, status, &body).into()),
    }
}

fn uploaded(area: &Area, media: MediaType, body: &[u8]) -> Result<Uploaded, Error> {
    let not_moxyd = || Error::Request("the answer is not one of moxyd".into());
    let received: Received = serde_json::from_slice(body).map_err(|_| not_moxyd())?;
    let image = match (media, received.width, received.height) {
        (MediaType::Files, ..) => None,
        (MediaType::Images, Some(width), Some(height)) => Some(UploadedImage {
            width,
            height,
            variants: received.variants,
        }),
        (MediaType::Images, ..) => return Err(not_moxyd()),
    };
    Ok(Uploaded {
        object: area.object(media, received.id).map_err(|_| not_moxyd())?,
        content_type: received.content_type,
        size: received.size,
        image,
    })
}

fn refused(area: &Area, status: StatusCode, body: &[u8]) -> Error {
    // If something between has answered instead of moxyd.
    let error = match status {
        StatusCode::REQUEST_TIMEOUT => "timeout",
        StatusCode::PAYLOAD_TOO_LARGE => "too_large",
        StatusCode::UNSUPPORTED_MEDIA_TYPE => "type_not_allowed",
        StatusCode::UNPROCESSABLE_ENTITY => "invalid_image",
        status => return area.moxyd.unexpected(status),
    };
    let refused = serde_json::from_slice(body).unwrap_or_else(|_| Refused {
        error: error.into(),
        message: format!("status {status}"),
    });
    Error::Refused(Refusal {
        status: status.as_u16(),
        error: refused.error,
        message: refused.message,
    })
}

#[derive(Serialize)]
struct Json<'a> {
    id: String,
    content_type: &'a str,
    size: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    orig: Option<String>,
    #[serde(flatten)]
    image: Option<ImageJson<'a>>,
}

#[derive(Serialize)]
struct ImageJson<'a> {
    width: u32,
    height: u32,
    url_template: String,
    variants: &'a BTreeMap<String, UploadedVariant>,
}

impl Serialize for Uploaded {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let object = &self.object;
        let image = match &self.image {
            Some(image) => Some(ImageJson {
                width: image.width,
                height: image.height,
                url_template: object.template().map_err(S::Error::custom)?.to_string(),
                variants: &image.variants,
            }),
            None => None,
        };
        Json {
            id: object.id().hyphenated().to_string(),
            content_type: &self.content_type,
            size: self.size,
            // Not served here is no error.
            orig: object.orig().ok().map(|url| url.to_string()),
            image,
        }
        .serialize(serializer)
    }
}
