use uuid::{Uuid, Variant};

use crate::{
    constants::{
        DATA_DIR, DEFAULT_TENANT, FILES_DIR, IMAGES_DIR, MAX_NAME_LEN, MAX_VALUE_LEN,
        MAX_VARIANT_LEN, META_FILE, NO_VALUE, ORIG_FILE,
    },
    error::{Error, Result},
    path::{join, join_dir},
};

/// One upload.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct ObjectId {
    pub bucket: String,
    /// `None` is the built-in default tenant.
    pub tenant: Option<Tenant>,
    pub media: MediaType,
    /// UUIDv7.
    pub id: Uuid,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Tenant {
    pub name: String,
    /// `None` for a tenant without a parameter.
    pub value: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum MediaType {
    Files,
    Images,
}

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

impl MediaType {
    fn dir(self) -> &'static str {
        match self {
            Self::Files => FILES_DIR,
            Self::Images => IMAGES_DIR,
        }
    }
}

impl Part {
    /// Also a part of the key derivation, see `crypto`.
    pub(crate) fn file_name(&self) -> &str {
        match self {
            Self::Orig => ORIG_FILE,
            Self::Meta => META_FILE,
            Self::Variant(name) => name,
        }
    }
}

impl ObjectId {
    pub(crate) fn validate(&self) -> Result<()> {
        if !is_name(&self.bucket) {
            return Err(Error::InvalidKey("bucket"));
        }

        if let Some(tenant) = &self.tenant {
            if !is_name(&tenant.name) {
                return Err(Error::InvalidKey("tenant name"));
            }
            if tenant.value.as_deref().is_some_and(|v| !is_value(v)) {
                return Err(Error::InvalidKey("tenant value"));
            }
        }

        if self.id.get_version_num() != 7 || self.id.get_variant() != Variant::RFC4122 {
            return Err(Error::InvalidKey("id is not a UUIDv7"));
        }

        Ok(())
    }

    /// `<prefix>/moxyd_data/<bucket>/<tenant>/<media>/<aa>/<bb>/<cc>/<dd>/<uuid7>/`
    pub(crate) fn uuid_dir(&self, prefix: &str) -> String {
        let tenant = self.tenant.as_ref().map_or(DEFAULT_TENANT, |t| &t.name);
        let [a, b, c, d, ..] = self.id.as_bytes();

        join_dir([
            prefix,
            DATA_DIR,
            &self.bucket,
            tenant,
            self.media.dir(),
            &format!("{a:02x}"),
            &format!("{b:02x}"),
            &format!("{c:02x}"),
            &format!("{d:02x}"),
            &self.id.hyphenated().to_string(),
        ])
    }

    /// Folder with all parts of the object: `<uuid dir>/<value>/`
    pub(crate) fn dir(&self, prefix: &str) -> String {
        let value = self.tenant.as_ref().and_then(|t| t.value.as_deref());

        join_dir([&self.uuid_dir(prefix), value.unwrap_or(NO_VALUE)])
    }
}

impl ObjectKey {
    pub(crate) fn validate(&self) -> Result<()> {
        self.object.validate()?;

        match &self.part {
            Part::Variant(name) if !is_variant(name) => Err(Error::InvalidKey("variant")),
            _ => Ok(()),
        }
    }

    pub(crate) fn path(&self, prefix: &str) -> String {
        join([&self.object.dir(prefix), self.part.file_name()])
    }
}

/// `[a-z][a-z0-9_-]*`
fn is_slug(s: &str) -> bool {
    s.starts_with(|c: char| c.is_ascii_lowercase())
        && s.bytes()
            .all(|b| matches!(b, b'a'..=b'z' | b'0'..=b'9' | b'_' | b'-'))
}

pub(crate) fn is_name(s: &str) -> bool {
    s.len() <= MAX_NAME_LEN && is_slug(s)
}

fn is_value(s: &str) -> bool {
    !matches!(s, "" | "." | ".." | NO_VALUE)
        && s.len() <= MAX_VALUE_LEN
        && s.bytes()
            .all(|b| matches!(b, b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'.' | b'_' | b'-'))
}

/// `[a-z][a-z0-9_-]*\.[a-z0-9]+`
fn is_variant(s: &str) -> bool {
    s.len() <= MAX_VARIANT_LEN
        && s.split_once('.').is_some_and(|(name, format)| {
            is_slug(name)
                && !format.is_empty()
                && format
                    .bytes()
                    .all(|b| matches!(b, b'a'..=b'z' | b'0'..=b'9'))
        })
}

#[cfg(test)]
mod tests {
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
                    for prefix in ["prod", "prod/", "/prod//"] {
                        assert_eq!(key.path(prefix), format!("prod/{expected}"));
                    }
                }
            }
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
    fn names() {
        for ok in ["a", "my-bucket", "a_1", "files", &"a".repeat(64)] {
            assert!(is_name(ok), "{ok}");
        }
        for bad in [
            "",
            "_default",
            "1a",
            "-a",
            "A",
            "aB",
            "a.b",
            "a/b",
            "a\n",
            "é",
            &"a".repeat(65),
        ] {
            assert!(!is_name(bad), "{bad:?}");
        }
    }

    #[test]
    fn values() {
        for ok in ["1", "a.b", "...", "__", "-", "A_z-9.", &"a".repeat(128)] {
            assert!(is_value(ok), "{ok}");
        }
        for bad in [
            "",
            ".",
            "..",
            "_",
            "a/b",
            "a b",
            "a\n",
            "é",
            "a\0",
            &"a".repeat(129),
        ] {
            assert!(!is_value(bad), "{bad:?}");
        }
    }

    #[test]
    fn variants() {
        let longest = format!("{}.webp", "a".repeat(195));
        for ok in ["small_1f9c03ab.webp", "a.b", "a-b.1", &longest] {
            assert!(is_variant(ok), "{ok}");
        }
        for bad in [
            "",
            "small",
            "small.",
            ".webp",
            "_orig",
            "_orig.webp",
            "a.b.c",
            "a/b.webp",
            "A.webp",
            "a.WEBP",
            "../a.webp",
            "a.webp\n",
            &format!("a{longest}"),
        ] {
            assert!(!is_variant(bad), "{bad:?}");
        }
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
