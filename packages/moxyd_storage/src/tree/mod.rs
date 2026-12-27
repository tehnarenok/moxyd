use moxyd_types::{MediaType, ORIG_NAME, ObjectId, Tenant, is_variant_file};

use crate::{
    constants::{DATA_DIR, DEFAULT_TENANT, FILES_DIR, IMAGES_DIR, META_FILE, NO_VALUE},
    error::{Error, Result},
    path::{join, join_dir},
};

/// One stored file of an upload.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct ObjectKey {
    pub object: ObjectId,
    pub part: Part,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Part {
    Orig,
    Meta,
    /// Opaque file name built by the caller, e.g. `small_1f9c03ab.webp`.
    Variant(String),
}

impl Part {
    /// Also a part of the key derivation, see `crypto`.
    pub(crate) fn file_name(&self) -> &str {
        match self {
            Self::Orig => ORIG_NAME,
            Self::Meta => META_FILE,
            Self::Variant(name) => name,
        }
    }
}

/// `<prefix>/moxyd_data/<bucket>/<tenant>/<media>/<aa>/<bb>/<cc>/<dd>/<uuid7>/`
pub fn uuid_dir(object: &ObjectId, prefix: &str) -> String {
    let tenant = object.tenant.as_ref().map_or(DEFAULT_TENANT, |t| &t.name);
    let media = match object.media {
        MediaType::Files => FILES_DIR,
        MediaType::Images => IMAGES_DIR,
    };
    let [a, b, c, d, ..] = object.id.as_bytes();

    join_dir([
        prefix,
        DATA_DIR,
        &object.bucket,
        tenant,
        media,
        &format!("{a:02x}"),
        &format!("{b:02x}"),
        &format!("{c:02x}"),
        &format!("{d:02x}"),
        &object.id.hyphenated().to_string(),
    ])
}

/// Folder with all parts of the object: `<uuid dir>/<value>/`
pub fn object_dir(object: &ObjectId, prefix: &str) -> String {
    let value = object.tenant.as_ref().and_then(|t| t.value.as_deref());

    join_dir([&uuid_dir(object, prefix), value.unwrap_or(NO_VALUE)])
}

/// Folder with all objects of a bucket, or of one tenant in it.
pub fn bucket_dir(bucket: &str, tenant: Option<&str>, prefix: &str) -> String {
    join_dir([prefix, DATA_DIR, bucket, tenant.unwrap_or_default()])
}

/// The object whose `_meta` is at `path`. `None` for every other path.
pub fn object_of_meta(path: &str, bucket: &str, prefix: &str) -> Option<ObjectId> {
    let rest = path.strip_prefix(&bucket_dir(bucket, None, prefix))?;
    let segments: Vec<&str> = rest.split('/').collect();
    let [tenant, media, _, _, _, _, id, value, META_FILE] = segments[..] else {
        return None;
    };

    let object = ObjectId {
        bucket: bucket.into(),
        tenant: (tenant != DEFAULT_TENANT).then(|| Tenant {
            name: tenant.into(),
            value: (value != NO_VALUE).then(|| value.into()),
        }),
        media: match media {
            FILES_DIR => MediaType::Files,
            IMAGES_DIR => MediaType::Images,
            _ => return None,
        },
        id: id.parse().ok()?,
    };
    let key = ObjectKey {
        object,
        part: Part::Meta,
    };
    // Also covers the folders that are not looked at above.
    (key.validate().is_ok() && key.path(prefix) == path).then_some(key.object)
}

impl ObjectKey {
    pub(crate) fn validate(&self) -> Result<()> {
        self.object.validate().map_err(Error::invalid_object)?;

        match &self.part {
            Part::Variant(name) if !is_variant_file(name) => Err(Error::InvalidKey("variant")),
            _ => Ok(()),
        }
    }

    pub(crate) fn path(&self, prefix: &str) -> String {
        join([&object_dir(&self.object, prefix), self.part.file_name()])
    }
}

#[cfg(test)]
mod tests {
    use uuid::Uuid;

    use super::*;

    const ID: &str = "01a2a995-da60-7abc-8def-0123456789ab";

    fn key(tenant: Option<(&str, Option<&str>)>, media: MediaType, part: Part) -> ObjectKey {
        ObjectKey {
            object: ObjectId {
                bucket: "my-bucket".into(),
                tenant: tenant.map(|(name, value)| Tenant {
                    name: name.into(),
                    value: value.map(Into::into),
                }),
                media,
                id: ID.parse().unwrap(),
            },
            part,
        }
    }

    #[test]
    fn paths() {
        use MediaType::{Files, Images};

        let tenants = [
            (None, "_default", "_"),
            (Some(("public", None)), "public", "_"),
            (Some(("users", Some("123"))), "users", "123"),
        ];
        let parts = [
            (Part::Orig, "_orig"),
            (Part::Meta, "_meta"),
            (Part::Variant("small_1f.webp".into()), "small_1f.webp"),
        ];

        for (tenant, tenant_dir, value_dir) in tenants {
            for (media, media_dir) in [(Files, "_files"), (Images, "_images")] {
                for (part, file) in &parts {
                    let key = key(tenant, media, part.clone());
                    let expected = format!(
                        "moxyd_data/my-bucket/{tenant_dir}/{media_dir}/01/a2/a9/95/{ID}/{value_dir}/{file}"
                    );

                    key.validate().unwrap();
                    assert_eq!(key.path(""), expected);
                    let object = (key.part == Part::Meta).then(|| key.object.clone());
                    for prefix in ["", "prod/"] {
                        let path = key.path(prefix);
                        assert_eq!(object_of_meta(&path, "my-bucket", prefix), object);
                    }
                    for prefix in ["prod", "prod/", "/prod//"] {
                        assert_eq!(key.path(prefix), format!("prod/{expected}"));
                    }
                }
            }
        }
    }

    #[test]
    fn paths_of_nothing() {
        let valid = format!("moxyd_data/my-bucket/users/_images/01/a2/a9/95/{ID}/123/_meta");
        assert!(object_of_meta(&valid, "my-bucket", "").is_some());
        for (from, to) in [
            ("my-bucket", "other"),
            ("users", "Users"),
            ("_images", "images"),
            ("/a2/", "/a3/"),
            ("/a2/", "/"),
            (ID, "01A2A995-DA60-7ABC-8DEF-0123456789AB"),
            (ID, "x"),
            ("123", "a b"),
            ("users", "_default"),
            ("_meta", "_meta/_meta"),
        ] {
            let path = valid.replace(from, to);
            assert_eq!(object_of_meta(&path, "my-bucket", ""), None, "{path}");
        }
    }

    #[test]
    fn exact_path() {
        let key = key(Some(("users", Some("123"))), MediaType::Images, Part::Orig);

        assert_eq!(
            key.path("prod/"),
            "prod/moxyd_data/my-bucket/users/_images/01/a2/a9/95/01a2a995-da60-7abc-8def-0123456789ab/123/_orig"
        );
    }

    #[test]
    fn validation_covers_every_field() {
        let valid = key(
            Some(("users", Some("1"))),
            MediaType::Files,
            Part::Variant("a.b".into()),
        );
        valid.validate().unwrap();

        let breakers: [fn(&mut ObjectKey); 7] = [
            |k| k.object.bucket = "..".into(),
            |k| k.object.tenant.as_mut().unwrap().name = "_default".into(),
            |k| k.object.tenant.as_mut().unwrap().value = Some("..".into()),
            |k| k.object.id = Uuid::nil(),
            |k| k.object.id = "01a2a995-da60-4abc-8def-0123456789ab".parse().unwrap(),
            |k| k.object.id = "01a2a995-da60-7abc-cdef-0123456789ab".parse().unwrap(),
            |k| k.part = Part::Variant("_meta".into()),
        ];
        for (i, break_it) in breakers.iter().enumerate() {
            let mut key = valid.clone();
            break_it(&mut key);
            assert!(matches!(key.validate(), Err(Error::InvalidKey(_))), "{i}");
        }
    }
}
