//! Encrypted file format, version 1. See the root `SPEC.md`, section 8.
//!
//! ```text
//! header: magic "MOXY" (4) | version u8 | key_id u32 BE | salt (32)
//! body:   chunks of 64 KiB plaintext, each followed by a 16-byte tag
//! ```

use std::{collections::HashMap, ops::Range};

use bytes::{Buf, Bytes, BytesMut};
use chacha20poly1305::{
    ChaCha20Poly1305, KeyInit, Tag,
    aead::{AeadInOut, inout::InOutBuf},
};
use hkdf::Hkdf;
use sha2::Sha256;
use uuid::Uuid;
use zeroize::Zeroizing;

use crate::{
    config::{EncryptionConfig, SecretKey},
    error::{Error, Result},
};

pub const MAGIC: &[u8; 4] = b"MOXY";
pub const HEADER_LEN: usize = 41;

const VERSION: u8 = 1;
const KEY_LEN: usize = 32;
const SALT_LEN: usize = 32;
const TAG_LEN: usize = 16;
const CHUNK_LEN: usize = 64 * 1024;
const SEALED_CHUNK_LEN: usize = CHUNK_LEN + TAG_LEN;
const KEY_INFO: &[u8] = b"moxyd/v1/file";

/// Name, id and content of the file that tells whether a key is the right one.
const CHECK_NAME: &str = "_key";
const CHECK_ID: Uuid = Uuid::nil();
const CHECK_CONTENT: &[u8] = b"moxyd";
const CHECK_LEN: usize = HEADER_LEN + CHECK_CONTENT.len() + TAG_LEN;

pub enum KeyCheck {
    Fits,
    /// Another process is writing the file, or crashed while it did.
    Unfinished,
}

pub struct Keyring {
    active: Option<u32>,
    keys: HashMap<u32, SecretKey>,
}

impl Keyring {
    pub fn new(config: Option<EncryptionConfig>) -> Result<Self> {
        let mut keys = HashMap::new();
        let Some(config) = config else {
            return Ok(Self { active: None, keys });
        };

        for key in config.keys {
            if key.key.as_bytes().len() != KEY_LEN {
                return Err(Error::InvalidConfig(format!(
                    "encryption key {} is not {KEY_LEN} bytes",
                    key.id
                )));
            }
            if keys.insert(key.id, key.key).is_some() {
                return Err(Error::InvalidConfig(format!(
                    "encryption key id {} is repeated",
                    key.id
                )));
            }
        }

        Ok(Self {
            active: Some(config.active_key).filter(|id| keys.contains_key(id)),
            keys,
        })
    }

    pub fn has_active(&self) -> bool {
        self.active.is_some()
    }

    /// Starts a new file under the active key.
    pub fn encryptor(&self, id: Uuid, file_name: &str) -> Result<Encryptor> {
        // `Storage::new` rejects encrypted buckets without an active key.
        let key_id = self
            .active
            .ok_or_else(|| Error::InvalidConfig("no active encryption key".into()))?;
        self.encryptor_with(key_id, id, file_name)
    }

    fn encryptor_with(&self, key_id: u32, id: Uuid, file_name: &str) -> Result<Encryptor> {
        let mut salt = [0; SALT_LEN];
        getrandom::fill(&mut salt).map_err(|err| Error::Backend(err.into()))?;
        let header = Header { key_id, salt };

        Ok(Encryptor {
            cipher: self.cipher(&header, id, file_name)?,
            header,
            buf: BytesMut::new(),
            index: 0,
        })
    }

    pub fn ids(&self) -> impl Iterator<Item = u32> {
        self.keys.keys().copied()
    }

    /// Content of a file that [`open_check`](Self::open_check) accepts.
    pub fn new_check(&self, key_id: u32) -> Result<Bytes> {
        let mut encryptor = self.encryptor_with(key_id, CHECK_ID, CHECK_NAME)?;
        let mut file = BytesMut::from(encryptor.header());
        let mut content = Bytes::from_static(CHECK_CONTENT);
        while let Some(chunk) = encryptor.push(&mut content) {
            file.extend_from_slice(&chunk);
        }
        file.extend_from_slice(&encryptor.finish());
        Ok(file.freeze())
    }

    /// `Corrupted` if the file was made with another key.
    pub fn open_check(&self, key_id: u32, file: &[u8]) -> Result<KeyCheck> {
        if file.len() < CHECK_LEN {
            return Ok(KeyCheck::Unfinished);
        }
        let (header, chunk) = file.split_at(HEADER_LEN);
        let header = Header::parse(header)?;
        if header.key_id != key_id {
            return Err(Error::Corrupted("file of another key"));
        }

        let mut chunk = BytesMut::from(chunk);
        self.cipher(&header, CHECK_ID, CHECK_NAME)?
            .open(0, true, &mut chunk)?;
        Ok(KeyCheck::Fits)
    }

    pub fn cipher(&self, header: &Header, id: Uuid, file_name: &str) -> Result<FileCipher> {
        let key_id = header.key_id;
        let master = self
            .keys
            .get(&key_id)
            .ok_or(Error::UnknownEncryptionKey { key_id })?;

        let mut key = Zeroizing::new([0; KEY_LEN]);
        Hkdf::<Sha256>::new(Some(&header.salt), master.as_bytes())
            .expand_multi_info(
                &[
                    KEY_INFO,
                    &[VERSION],
                    &key_id.to_be_bytes(),
                    id.as_bytes(),
                    file_name.as_bytes(),
                ],
                key.as_mut_slice(),
            )
            .expect("32 bytes is a valid HKDF-SHA256 output length");

        Ok(FileCipher(ChaCha20Poly1305::new((&*key).into())))
    }
}

#[derive(Clone, Debug)]
pub struct Header {
    key_id: u32,
    salt: [u8; SALT_LEN],
}

impl Header {
    pub fn parse(bytes: &[u8]) -> Result<Self> {
        let bytes: &[u8; HEADER_LEN] = bytes
            .try_into()
            .map_err(|_| Error::Corrupted("incomplete header"))?;
        if !bytes.starts_with(MAGIC) {
            return Err(Error::Corrupted("wrong magic"));
        }
        if bytes[4] != VERSION {
            return Err(Error::UnsupportedVersion { version: bytes[4] });
        }

        Ok(Self {
            key_id: u32::from_be_bytes(bytes[5..9].try_into().expect("4 bytes")),
            salt: bytes[9..].try_into().expect("32 bytes"),
        })
    }

    fn to_bytes(&self) -> [u8; HEADER_LEN] {
        let mut bytes = [0; HEADER_LEN];
        bytes[..4].copy_from_slice(MAGIC);
        bytes[4] = VERSION;
        bytes[5..9].copy_from_slice(&self.key_id.to_be_bytes());
        bytes[9..].copy_from_slice(&self.salt);
        bytes
    }
}

/// Cipher of a single file. Its key is wiped on drop.
pub struct FileCipher(ChaCha20Poly1305);

impl FileCipher {
    /// Encrypts in place and appends the tag.
    fn seal(&self, index: u64, last: bool, chunk: &mut BytesMut) {
        let tag = self
            .0
            .encrypt_inout_detached(
                &nonce(index, last).into(),
                b"",
                InOutBuf::from(chunk.as_mut()),
            )
            .expect("a chunk is far below the cipher's length limit");
        chunk.extend_from_slice(&tag);
    }

    /// Verifies the tag, removes it and decrypts in place.
    pub fn open(&self, index: u64, last: bool, chunk: &mut BytesMut) -> Result<()> {
        let len = chunk
            .len()
            .checked_sub(TAG_LEN)
            .ok_or(Error::Corrupted("incomplete chunk"))?;
        let tag = chunk.split_off(len);
        let tag = Tag::try_from(&tag[..]).expect("16 bytes");

        self.0
            .decrypt_inout_detached(
                &nonce(index, last).into(),
                b"",
                InOutBuf::from(chunk.as_mut()),
                &tag,
            )
            .map_err(|_| Error::Corrupted("authentication failed"))
    }
}

/// 11-byte big-endian chunk counter, then the last chunk flag.
fn nonce(index: u64, last: bool) -> [u8; 12] {
    let mut nonce = [0; 12];
    nonce[3..11].copy_from_slice(&index.to_be_bytes());
    nonce[11] = last.into();
    nonce
}

pub struct Encryptor {
    header: Header,
    cipher: FileCipher,
    buf: BytesMut,
    index: u64,
}

impl Encryptor {
    pub fn header(&self) -> Bytes {
        Bytes::copy_from_slice(&self.header.to_bytes())
    }

    /// Takes bytes from `data` and returns the next finished chunk. Call until
    /// it returns `None`: then `data` is empty.
    ///
    /// A full chunk is held back until more data arrives, because it may turn
    /// out to be the last one.
    pub fn push(&mut self, data: &mut Bytes) -> Option<Bytes> {
        if self.buf.capacity() == 0 && !data.is_empty() {
            self.buf.reserve(SEALED_CHUNK_LEN);
        }

        let n = data.len().min(CHUNK_LEN - self.buf.len());
        self.buf.extend_from_slice(&data[..n]);
        data.advance(n);

        (!data.is_empty()).then(|| self.take(false))
    }

    pub fn finish(mut self) -> Bytes {
        self.take(true)
    }

    fn take(&mut self, last: bool) -> Bytes {
        let mut chunk = std::mem::take(&mut self.buf);
        self.cipher.seal(self.index, last, &mut chunk);
        self.index += 1;
        chunk.freeze()
    }
}

/// Chunk positions of an encrypted file, derived from its size alone.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Layout {
    /// Plaintext size.
    pub size: u64,
    chunks: u64,
}

impl Layout {
    pub fn new(stored_size: u64) -> Result<Self> {
        const SEALED: u64 = SEALED_CHUNK_LEN as u64;
        const TAG: u64 = TAG_LEN as u64;

        let body = stored_size.saturating_sub(HEADER_LEN as u64);
        let chunks = body.div_ceil(SEALED);
        let last = body - chunks.saturating_sub(1) * SEALED;
        // Only the single chunk of an empty file may be empty.
        if last < TAG || (last == TAG && chunks > 1) {
            return Err(Error::Corrupted("impossible size"));
        }

        Ok(Self {
            size: body - chunks * TAG,
            chunks,
        })
    }

    /// How much to read of a file with an unknown size for its first `len`
    /// plaintext bytes.
    pub fn stored_start(len: u64) -> u64 {
        let chunks = len.div_ceil(CHUNK_LEN as u64).max(1);
        HEADER_LEN as u64 + chunks * SEALED_CHUNK_LEN as u64
    }

    /// Chunks needed for a plaintext range. Never empty: an empty range still
    /// takes the chunk it points to, so that every read verifies something.
    pub fn chunks_for(&self, range: &Range<u64>) -> Range<u64> {
        let first = range.start / CHUNK_LEN as u64;
        let last = range.end.saturating_sub(1).max(range.start) / CHUNK_LEN as u64;
        first..(last + 1).min(self.chunks)
    }

    /// Stored bytes of a range of chunks.
    pub fn stored_range(&self, chunks: &Range<u64>) -> Range<u64> {
        let offset = |chunk: u64| HEADER_LEN as u64 + chunk * SEALED_CHUNK_LEN as u64;
        let stored_size = HEADER_LEN as u64 + self.size + self.chunks * TAG_LEN as u64;
        offset(chunks.start)..offset(chunks.end).min(stored_size)
    }

    /// Plaintext bytes of one chunk.
    pub fn plain_range(&self, chunk: u64) -> Range<u64> {
        let start = chunk * CHUNK_LEN as u64;
        start..(start + CHUNK_LEN as u64).min(self.size)
    }

    pub fn is_last(&self, chunk: u64) -> bool {
        chunk + 1 == self.chunks
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::EncryptionKey;

    fn sealed_size(size: u64) -> u64 {
        41 + size + 16 * size.div_ceil(65536).max(1)
    }

    #[test]
    fn layout_matches_the_encryptor() {
        let keyring = Keyring::new(Some(EncryptionConfig {
            active_key: 1,
            keys: vec![EncryptionKey {
                id: 1,
                key: SecretKey::new([7; 32]),
            }],
        }))
        .unwrap();

        for size in [0, 1, 65535, 65536, 65537, 131072, 131073] {
            let mut encryptor = keyring.encryptor(Uuid::nil(), "_orig").unwrap();
            let mut data = Bytes::from(vec![1; size]);
            let mut stored = encryptor.header().len();
            while let Some(chunk) = encryptor.push(&mut data) {
                stored += chunk.len();
            }
            stored += encryptor.finish().len();

            assert_eq!(stored as u64, sealed_size(size as u64));
            assert_eq!(Layout::new(stored as u64).unwrap().size, size as u64);
        }
    }

    #[test]
    fn impossible_sizes() {
        for stored in [0, 40, 41, 56, 41 + 65552 + 1, 41 + 65552 + 16] {
            assert!(Layout::new(stored).is_err(), "{stored}");
        }
        for stored in [57, 58, 41 + 65552, 41 + 65552 + 17] {
            assert!(Layout::new(stored).is_ok(), "{stored}");
        }
    }

    #[test]
    fn chunk_ranges() {
        let layout = Layout::new(sealed_size(65536 * 2 + 10)).unwrap();

        for (range, chunks) in [
            (0..1, 0..1),
            (0..65536, 0..1),
            (0..65537, 0..2),
            (65535..65536, 0..1),
            (65536..65537, 1..2),
            (65536..65536, 1..2),
            (131072..131082, 2..3),
            (0..131082, 0..3),
        ] {
            assert_eq!(layout.chunks_for(&range), chunks, "{range:?}");
        }
        assert_eq!(layout.stored_range(&(0..1)), 41..41 + 65552);
        assert_eq!(
            layout.stored_range(&(1..3)),
            41 + 65552..41 + 65552 * 2 + 10 + 16
        );
    }
}
