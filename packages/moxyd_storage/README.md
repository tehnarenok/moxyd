# moxyd_storage

Writes, reads, deletes and encrypts objects, in S3 or in a folder. The only crate that knows where files are.

- Everything is a stream, so a large file does not need much memory.
- **Encryption** with ChaCha20-Poly1305, in chunks: a part of a file can be read without the rest, and a changed file is noticed.
- A file appears only when it is complete.

```rust,no_run
use std::collections::HashMap;
use bytes::Bytes;
use futures::{TryStreamExt, stream};
use moxyd_storage::*;

#[tokio::main]
async fn main() -> Result<()> {
    let main = BackendConfig::Fs(FsConfig { path: "./data".into(), prefix: None });
    let family = BucketConfig {
        storage: "main".into(),
        encryption: true,
        allow_plaintext: false,
    };
    let storage = Storage::new(StorageConfig {
        storages: HashMap::from([("main".into(), main)]),
        encryption: Some(EncryptionConfig {
            active_key: 1,
            keys: vec![EncryptionKey { id: 1, key: SecretKey::new([7; 32]) }],
        }),
        buckets: HashMap::from([("family".into(), family)]),
    })?;

    let object = ObjectId {
        bucket: "family".into(),
        tenant: None,
        media: MediaType::Files,
        id: uuid::Uuid::now_v7(),
    };
    let key = ObjectKey { object, part: Part::Orig };
    storage.write(&key, stream::iter([Ok("hello".into())])).await?;

    let file = storage.read(&key, 1..4).await?;
    let data: Vec<Bytes> = file.body.try_collect().await?;
    assert_eq!(data.concat(), b"ell");
    Ok(())
}
```

## Tests

`cargo test -p moxyd_storage` uses a folder. With a server for S3, the same tests run there too:

```sh
MOXYD_TEST_S3_ENDPOINT=http://localhost:9000 MOXYD_TEST_S3_BUCKET=test \
MOXYD_TEST_S3_ACCESS_KEY=… MOXYD_TEST_S3_SECRET_KEY=… cargo test -p moxyd_storage
```

More: [specification](SPEC.md).
