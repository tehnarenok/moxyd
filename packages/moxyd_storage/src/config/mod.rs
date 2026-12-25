use std::{collections::HashMap, fmt, path::PathBuf};

use base64::{Engine, engine::general_purpose::STANDARD};
use serde::{Deserialize, Deserializer, de};
use zeroize::Zeroizing;

/// Typed config. Loading files and expanding environment variables is up to the
/// caller. Field names follow the root `SPEC.md`, section 2.
#[derive(Clone, Debug, Default, Deserialize)]
pub struct StorageConfig {
    pub storages: HashMap<String, BackendConfig>,
    #[serde(default)]
    pub encryption: Option<EncryptionConfig>,
    pub buckets: HashMap<String, BucketConfig>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(tag = "type", rename_all = "lowercase")]
pub enum BackendConfig {
    S3(S3Config),
    Fs(FsConfig),
}

#[derive(Clone, Deserialize)]
pub struct S3Config {
    /// AWS when absent.
    #[serde(default)]
    pub endpoint: Option<String>,
    /// `us-east-1` when absent.
    #[serde(default)]
    pub region: Option<String>,
    pub bucket: String,
    pub access_key: String,
    pub secret_key: String,
    #[serde(default)]
    pub prefix: Option<String>,
}

#[derive(Clone, Debug, Deserialize)]
pub struct FsConfig {
    pub path: PathBuf,
    #[serde(default)]
    pub prefix: Option<String>,
}

#[derive(Clone, Debug, Deserialize)]
pub struct EncryptionConfig {
    /// Key for new files.
    pub active_key: u32,
    /// Every key that was ever active.
    pub keys: Vec<EncryptionKey>,
}

#[derive(Clone, Debug, Deserialize)]
pub struct EncryptionKey {
    pub id: u32,
    pub key: SecretKey,
}

#[derive(Clone, Debug, Deserialize)]
pub struct BucketConfig {
    pub storage: String,
    #[serde(default)]
    pub encryption: bool,
    /// Lets an encrypted bucket return files that were stored unencrypted.
    #[serde(default)]
    pub allow_plaintext: bool,
}

/// Master key. Wiped on drop and hidden in `Debug`. Deserialized from base64.
///
/// The length is checked by `Storage::new`.
#[derive(Clone)]
pub struct SecretKey(Zeroizing<Vec<u8>>);

impl SecretKey {
    pub fn new(bytes: impl Into<Vec<u8>>) -> Self {
        Self(Zeroizing::new(bytes.into()))
    }

    pub(crate) fn as_bytes(&self) -> &[u8] {
        &self.0
    }
}

impl fmt::Debug for SecretKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("SecretKey(..)")
    }
}

impl<'de> Deserialize<'de> for SecretKey {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = Zeroizing::new(String::deserialize(deserializer)?);

        // The decoder's own error quotes a byte of the key.
        STANDARD
            .decode(text.trim())
            .map(Self::new)
            .map_err(|_| de::Error::custom("encryption key is not valid base64"))
    }
}

impl fmt::Debug for S3Config {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("S3Config")
            .field("endpoint", &self.endpoint)
            .field("region", &self.region)
            .field("bucket", &self.bucket)
            .field("access_key", &"..")
            .field("secret_key", &"..")
            .field("prefix", &self.prefix)
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const CONFIG: &str = r#"{
        "storages": {
            "local": { "type": "fs", "path": "/data" },
            "cloud": {
                "type": "s3", "endpoint": "http://localhost", "bucket": "media",
                "access_key": "visible-id", "secret_key": "visible-secret", "prefix": "prod"
            }
        },
        "encryption": {
            "active_key": 1,
            "keys": [{ "id": 1, "key": "QkJCQkJCQkJCQkJCQkJCQkJCQkJCQkJCQkJCQkJCQkI=" }]
        },
        "buckets": { "family": { "storage": "local", "encryption": true, "ttl": "never" } }
    }"#;

    #[test]
    fn deserializes_the_documented_shape() {
        let config: StorageConfig = serde_json::from_str(CONFIG).unwrap();

        assert!(matches!(&config.storages["local"], BackendConfig::Fs(_)));
        assert!(matches!(&config.storages["cloud"], BackendConfig::S3(_)));
        assert!(config.buckets["family"].encryption);
        assert!(!config.buckets["family"].allow_plaintext);

        let key = &config.encryption.unwrap().keys[0].key;
        assert_eq!(key.as_bytes(), [0x42; 32]);
    }

    #[test]
    fn debug_hides_secrets() {
        let config: StorageConfig = serde_json::from_str(CONFIG).unwrap();
        let text = format!("{config:?}");

        assert!(!text.contains("visible"), "{text}");
        assert!(!text.contains("66, 66"), "{text}");
    }

    #[test]
    fn key_errors_do_not_quote_the_key() {
        let err = serde_json::from_str::<SecretKey>(r#""visible!""#).unwrap_err();
        assert!(!err.to_string().contains("visible"), "{err}");
    }
}
