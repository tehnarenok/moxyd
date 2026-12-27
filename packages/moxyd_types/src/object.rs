use std::fmt;

use uuid::{Uuid, Variant};

use crate::names::{is_name, is_value};

/// One upload.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct ObjectId {
    pub bucket: String,
    /// `None` for an object without a tenant.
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

impl MediaType {
    /// In URLs, in tokens and in the config.
    pub fn name(self) -> &'static str {
        match self {
            Self::Files => "files",
            Self::Images => "images",
        }
    }
}

/// Which field of an [`ObjectId`] is wrong. Every crate turns it into its own
/// error.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InvalidField {
    Bucket,
    TenantName,
    TenantValue,
    /// Not a UUIDv7.
    Id,
}

impl ObjectId {
    pub fn validate(&self) -> Result<(), InvalidField> {
        if !is_name(&self.bucket) {
            return Err(InvalidField::Bucket);
        }

        if let Some(tenant) = &self.tenant {
            if !is_name(&tenant.name) {
                return Err(InvalidField::TenantName);
            }
            if tenant.value.as_deref().is_some_and(|v| !is_value(v)) {
                return Err(InvalidField::TenantValue);
            }
        }

        if self.id.get_version_num() != 7 || self.id.get_variant() != Variant::RFC4122 {
            return Err(InvalidField::Id);
        }

        Ok(())
    }
}

/// As in URLs: `my-bucket/users/123/images/<id>`. For logs.
impl fmt::Display for ObjectId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}/", self.bucket)?;
        if let Some(tenant) = &self.tenant {
            write!(f, "{}/", tenant.name)?;
            if let Some(value) = &tenant.value {
                write!(f, "{value}/")?;
            }
        }
        write!(f, "{}/{}", self.media.name(), self.id.hyphenated())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_is_like_the_url() {
        let id = "01a2a995-da60-7abc-8def-0123456789ab";
        let tenant = |value: Option<&str>| {
            Some(Tenant {
                name: "users".into(),
                value: value.map(Into::into),
            })
        };
        for (tenant, media, expected) in [
            (None, MediaType::Files, "b/files/"),
            (tenant(None), MediaType::Images, "b/users/images/"),
            (tenant(Some("1")), MediaType::Files, "b/users/1/files/"),
        ] {
            let object = ObjectId {
                bucket: "b".into(),
                tenant,
                media,
                id: id.parse().unwrap(),
            };
            assert_eq!(object.to_string(), format!("{expected}{id}"));
        }
    }

    #[test]
    fn validation_covers_every_field() {
        let id = |text: &str| text.parse::<Uuid>().unwrap();
        let valid = ObjectId {
            bucket: "my-bucket".into(),
            tenant: Some(Tenant {
                name: "users".into(),
                value: Some("1".into()),
            }),
            media: MediaType::Files,
            id: id("01a2a995-da60-7abc-8def-0123456789ab"),
        };
        assert_eq!(valid.validate(), Ok(()));

        let with = |change: &dyn Fn(&mut ObjectId)| {
            let mut object = valid.clone();
            change(&mut object);
            object.validate()
        };
        assert_eq!(with(&|o| o.tenant = None), Ok(()));
        assert_eq!(with(&|o| o.tenant.as_mut().unwrap().value = None), Ok(()));

        assert_eq!(with(&|o| o.bucket = "..".into()), Err(InvalidField::Bucket));
        assert_eq!(
            with(&|o| o.tenant.as_mut().unwrap().name = "_default".into()),
            Err(InvalidField::TenantName)
        );
        assert_eq!(
            with(&|o| o.tenant.as_mut().unwrap().value = Some("..".into())),
            Err(InvalidField::TenantValue)
        );
        for bad in [
            "00000000-0000-0000-0000-000000000000",
            // Version 4, and the wrong variant.
            "01a2a995-da60-4abc-8def-0123456789ab",
            "01a2a995-da60-7abc-cdef-0123456789ab",
        ] {
            assert_eq!(with(&|o| o.id = id(bad)), Err(InvalidField::Id), "{bad}");
        }
    }
}
