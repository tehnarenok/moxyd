//! Reading without credentials, for `moxyd_cli`.

use super::*;

async fn collect(original: Original) -> Result<Vec<u8>> {
    let parts: Vec<Bytes> = original.read().await?.try_collect().await?;
    Ok(parts.concat())
}

#[tokio::test]
async fn objects_and_originals() {
    let env = Env::new();
    let text = vec![b'x'; MAX_FILE as usize];
    let upload = async |place, data| {
        let area = area(place, MediaType::Files);
        env.upload(&area, data).await.unwrap().object
    };
    let file = upload(USER, text.clone()).await;
    let public = upload(PUBLIC, b"%PDF-1.7".to_vec()).await;

    let list = async |tenant| {
        let objects = env.core.objects(BUCKET, tenant).unwrap();
        objects.try_collect::<Vec<_>>().await.unwrap()
    };
    assert_eq!(list(None).await.len(), 2);
    assert_eq!(list(Some("users")).await, std::slice::from_ref(&file));
    assert!(matches!(
        env.core.objects("unknown", None),
        Err(Error::NotFound)
    ));

    // Also after its TTL.
    internals::set_now(&env.core, at(NOW) + 91 * DAY);
    let original = env.core.original(&file).await.unwrap();
    assert_eq!((original.size(), original.extension()), (MAX_FILE, None));
    assert!(collect(original).await.unwrap() == text);
    let original = env.core.original(&public).await.unwrap();
    assert_eq!(original.extension(), Some("pdf"));

    let mut missing = file;
    missing.tenant = None;
    let result = env.core.original(&missing).await;
    assert!(matches!(result, Err(Error::NotFound)));
}

/// Every chunk is valid, so only the hash tells.
#[tokio::test]
async fn replaced_content() {
    let env = Env::new();
    let area = area(USER, MediaType::Files);
    let object = env.upload(&area, "some text").await.unwrap().object;
    for content in ["same size", "longer than before", ""] {
        let key = crate::read::key(&object, Part::Orig);
        let body = stream::iter([Ok(Bytes::from(content))]);
        env.core.inner.store.write(&key, body).await.unwrap();

        let original = env.core.original(&object).await.unwrap();
        let result = collect(original).await;
        assert!(matches!(result, Err(Error::Storage(_))), "{content}");
    }
}
