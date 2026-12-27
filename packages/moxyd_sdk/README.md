# moxyd_sdk

For backends in Rust that use moxyd: links for uploads, cookies, and URLs of files and images. Almost everything is calculated locally, without asking moxyd.

You need a config from moxyd, which has no secret, and the secret of your backend:

```sh
moxyd config sdk backend > moxyd-sdk.json
```

```rust,no_run
use std::{env, error::Error, fs, time::Duration};
use moxyd_sdk::{Config, MediaType, Moxyd, Secret, Settings, Uuid};

const HOUR: Duration = Duration::from_secs(3600);

fn connect() -> Result<Moxyd, Box<dyn Error>> {
    Ok(Moxyd::new(Settings {
        config: Config::from_json(&fs::read_to_string("moxyd-sdk.json")?)?,
        secret: Secret::from_base64(&env::var("BACKEND_SECRET")?)?,
        cookie_domain: Some("example.com".into()),
        endpoint: Some("http://moxyd:8080".into()),
    })?)
}

async fn example(moxyd: Moxyd, user_id: &str, id: Uuid) -> Result<(), Box<dyn Error>> {
    // At the start: do the secret, the clock and the config fit?
    moxyd.check_connection().await?;

    // Everything of one user. The id must come from the session.
    let area = moxyd.bucket("my-bucket")?.tenant_value("users", user_id)?;

    // A link for the browser to upload one image, up to 10 MiB. It works once.
    let url = area.upload_url(MediaType::Images, Some(10 << 20), HOUR)?;

    // The page sends back the id of the new image. It is all that you have to store.
    let image = area.object(MediaType::Images, id)?;
    if image.exists().await? {
        // For somebody with the cookie, or in a public place.
        let src = image.variant("small")?.to_string();
        // For everybody who has this link.
        let src = image.variant("small")?.signed(HOUR)?;
    }

    // The value of `Set-Cookie`: the browser may read everything of this user.
    let cookie = moxyd.cookie([&area], HOUR)?;
    Ok(())
}
```

## Uploads through the backend

If the backend has the file itself, or has to check it first. It is sent as a stream and never collected:

```rust,no_run
use bytes::Bytes;
use futures_util::Stream;
use moxyd_sdk::{Area, MediaType, Result, Uploaded};

async fn upload<S>(area: Area, body: S) -> Result<Uploaded>
where
    S: Stream<Item = std::io::Result<Bytes>> + Send,
{
    area.upload(MediaType::Files).max_size(50 << 20).send(body).await
}
```

An error in the stream means that nothing is stored.

## Features

| Feature | Default | |
|---|---|---|
| `client` | On | Requests to moxyd: `exists`, `check_connection`, `upload`. Without it there are no HTTP dependencies |
| `tls` | Off | For an `endpoint` with `https` |
| `otel` | Off | moxyd goes on with the trace of the backend |

Requests write logs and spans with `tracing`. Errors never contain a token or the secret.

More: [specification](SPEC.md), [example with a config](../../examples/users/).
