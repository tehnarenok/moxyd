//! `_meta`: what is known about an object. Written once and last, so an object
//! exists only if it has one.

use std::sync::Arc;

use bytes::Bytes;
use futures::TryStreamExt;
use moxyd_image::ImageInfo;
use moxyd_storage::{MediaType, ObjectId, ObjectKey, Part};
use serde::{Deserialize, Serialize};
use sha2::{Sha256, digest::Output};

use crate::{
    error::{BoxError, Error, Result},
    store::Store,
    types,
};

const VERSION: u32 = 1;
/// Far above what a record can have.
const MAX_LEN: u64 = 64 * 1024;

/// Unknown fields are ignored: a newer moxyd may add some.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Meta {
    version: u32,
    bucket: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    tenant: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    value: Option<String>,
    #[serde(flatten)]
    media: Media,
    pub content_type: String,
    pub size: u64,
    sha256: String,
}

/// What is known only for one kind of media. A new kind is a new entry here. Its
/// fields are next to those of `Meta` and must not have the same names.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "lowercase")]
pub enum Media {
    Files,
    Images { image: Image },
}

/// Everything that tells later which formats fit, without reading the original.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Image {
    /// After EXIF orientation, like `height`.
    width: u32,
    height: u32,
    alpha: bool,
    /// See `ImageInfo::decode_memory`.
    decode_memory: u64,
}

impl From<ImageInfo> for Media {
    /// Without the format, which is in `content_type`.
    fn from(image: ImageInfo) -> Self {
        Self::Images {
            image: Image {
                width: image.width,
                height: image.height,
                alpha: image.alpha,
                decode_memory: image.decode_memory,
            },
        }
    }
}

impl Media {
    fn kind(&self) -> MediaType {
        match self {
            Self::Files => MediaType::Files,
            Self::Images { .. } => MediaType::Images,
        }
    }
}

impl Meta {
    pub fn new(
        object: &ObjectId,
        content_type: &str,
        size: u64,
        sha256: Output<Sha256>,
        media: Media,
    ) -> Self {
        let tenant = object.tenant.as_ref();
        Self {
            version: VERSION,
            bucket: object.bucket.clone(),
            tenant: tenant.map(|tenant| tenant.name.clone()),
            value: tenant.and_then(|tenant| tenant.value.clone()),
            media,
            content_type: content_type.into(),
            size,
            sha256: hex(sha256),
        }
    }

    pub fn to_json(&self) -> Bytes {
        serde_json::to_vec(self)
            .expect("only strings and numbers")
            .into()
    }

    fn from_json(json: &[u8]) -> Result<Self, BoxError> {
        /// Read first, because another version may change everything else.
        #[derive(Deserialize)]
        struct Version {
            version: u32,
        }

        let Version { version } = serde_json::from_slice(json)?;
        if version != VERSION {
            return Err(format!("unsupported version {version} of the metadata").into());
        }
        Ok(serde_json::from_slice(json)?)
    }

    /// Whether this is the content that was uploaded.
    pub fn describes(&self, size: u64, sha256: Output<Sha256>) -> bool {
        self.size == size && self.sha256 == hex(sha256)
    }

    fn belongs_to(&self, object: &ObjectId) -> bool {
        let tenant = object.tenant.as_ref();
        self.bucket == object.bucket
            && self.tenant.as_deref() == tenant.map(|tenant| tenant.name.as_str())
            && self.value.as_deref() == tenant.and_then(|tenant| tenant.value.as_deref())
            && self.media.kind() == object.media
    }

    /// `None` if this is not a valid record of an image.
    pub fn image(&self) -> Option<ImageInfo> {
        let format = types::by_mime(&self.content_type)?.source_format()?;
        let Media::Images { image } = self.media else {
            return None;
        };
        Some(ImageInfo {
            format,
            width: image.width,
            height: image.height,
            alpha: image.alpha,
            decode_memory: image.decode_memory,
        })
    }
}

fn hex(hash: Output<Sha256>) -> String {
    hash.iter().map(|byte| format!("{byte:02x}")).collect()
}

impl Store {
    /// `NotFound` if there is none, or if it belongs to another object.
    pub async fn load_meta(&self, object: &ObjectId) -> Result<Arc<Meta>> {
        let key = ObjectKey {
            object: object.clone(),
            part: Part::Meta,
        };
        let file = self.read(&key, ..).await?;
        if file.size > MAX_LEN {
            return Err(self.failed(&key, "the metadata is too large"));
        }
        let json: Vec<Bytes> = file.body.try_collect().await?;
        let meta = Meta::from_json(&json.concat()).map_err(|err| self.failed(&key, err))?;

        if !meta.belongs_to(object) {
            tracing::error!(
                ?object,
                "the metadata belongs to another object, was it moved?"
            );
            return Err(Error::NotFound);
        }
        Ok(Arc::new(meta))
    }
}

#[cfg(test)]
mod tests {
    use moxyd_image::SourceFormat;
    use moxyd_storage::Tenant;
    use sha2::Digest;

    use super::*;

    /// Must be readable forever.
    const SAMPLE: &str = r#"{"version":1,"bucket":"my-bucket","tenant":"users","value":"123","type":"images","image":{"width":4284,"height":5712,"alpha":false,"decode_memory":171291456},"content_type":"image/heic","size":2417733,"sha256":"e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"}"#;
    const SMALL: &str = r#"{"version":1,"bucket":"my-bucket","type":"files","content_type":"application/pdf","size":0,"sha256":"e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"}"#;

    fn object() -> ObjectId {
        ObjectId {
            bucket: "my-bucket".into(),
            tenant: Some(Tenant {
                name: "users".into(),
                value: Some("123".into()),
            }),
            media: MediaType::Images,
            id: "01a2a995-da60-7abc-8def-0123456789ab".parse().unwrap(),
        }
    }

    #[test]
    fn stored_samples() {
        let info = ImageInfo {
            format: SourceFormat::Heic,
            width: 4284,
            height: 5712,
            alpha: false,
            decode_memory: 171_291_456,
        };
        let hash = Sha256::digest(b"");
        let image = Meta::new(&object(), "image/heic", 2_417_733, hash, info.into());
        assert_eq!(image.to_json(), SAMPLE);
        assert_eq!(Meta::from_json(SAMPLE.as_bytes()).unwrap(), image);
        assert_eq!(image.image(), Some(info));

        let object = ObjectId {
            tenant: None,
            media: MediaType::Files,
            ..object()
        };
        let file = Meta::new(&object, "application/pdf", 0, hash, Media::Files);
        assert_eq!(file.to_json(), SMALL);
        assert_eq!(Meta::from_json(SMALL.as_bytes()).unwrap(), file);
        assert_eq!(file.image(), None);
    }

    #[test]
    fn newer_records() {
        let more = SAMPLE.replacen('{', r#"{"new":[1],"#, 1);
        assert!(Meta::from_json(more.as_bytes()).is_ok());
        let more = SAMPLE.replacen(r#""width""#, r#""new":1,"width""#, 1);
        let known = Meta::from_json(SAMPLE.as_bytes()).unwrap();
        assert_eq!(Meta::from_json(more.as_bytes()).unwrap(), known);

        for bad in [
            r#"{"version":2}"#,
            r#"{"version":0}"#,
            r#"{"version":1}"#,
            "{}",
            "",
            &SAMPLE[1..],
        ] {
            assert!(Meta::from_json(bad.as_bytes()).is_err(), "{bad}");
        }
        let err = Meta::from_json(br#"{"version":2}"#).unwrap_err();
        assert!(err.to_string().contains("version 2"));
    }

    /// What is known only for one kind of media belongs to it.
    #[test]
    fn records_that_make_no_sense() {
        let parse = |json: &str| Meta::from_json(json.as_bytes());
        let images = SMALL.replace(r#""files""#, r#""images""#);
        let err = parse(&images).unwrap_err().to_string();
        assert!(err.contains("`image`"), "{err}");

        for json in [SAMPLE, SMALL] {
            let kind = match json == SAMPLE {
                true => r#""images""#,
                false => r#""files""#,
            };
            for other in [r#""video""#, r#""Files""#, "null"] {
                assert!(parse(&json.replace(kind, other)).is_err(), "{other}");
            }
            let without = json.replace(&format!(r#""type":{kind},"#), "");
            assert!(parse(&without).is_err());
        }

        // An unknown field of a file.
        let file = parse(&SAMPLE.replace(r#""images""#, r#""files""#)).unwrap();
        assert_eq!(file.media, Media::Files);
        let largest = SAMPLE.replace("171291456", &u64::MAX.to_string());
        assert_eq!(
            parse(&largest).unwrap().image().unwrap().decode_memory,
            u64::MAX
        );
    }

    #[test]
    fn belongs_to_one_place() {
        let meta = Meta::from_json(SAMPLE.as_bytes()).unwrap();
        let with = |change: &dyn Fn(&mut ObjectId)| {
            let mut object = object();
            change(&mut object);
            meta.belongs_to(&object)
        };
        assert!(with(&|_| {}));
        assert!(!with(&|o| o.bucket = "other".into()));
        assert!(!with(&|o| o.tenant = None));
        assert!(!with(&|o| o.tenant.as_mut().unwrap().name = "a".into()));
        assert!(!with(&|o| o.tenant.as_mut().unwrap().value = None));
        assert!(!with(
            &|o| o.tenant.as_mut().unwrap().value = Some("1".into())
        ));
        assert!(!with(&|o| o.media = MediaType::Files));
    }
}
