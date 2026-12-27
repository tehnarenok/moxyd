# moxyd_proxy

HTTP for [`moxyd_core`](../moxyd_core/). It turns a request into a call, and the result into a response: status codes, caching, `Range`, CORS, cookies, slow clients, and a clean stop.

It decides nothing about access or content.

```rust,no_run
use moxyd_core::Core;
use moxyd_proxy::{Proxy, ProxyConfig};
use tokio::{net::TcpListener, signal::ctrl_c};

async fn serve(core: Core, config: ProxyConfig) -> Result<(), Box<dyn std::error::Error>> {
    let listener = TcpListener::bind("127.0.0.1:8080").await?;
    let proxy = Proxy::new(core, config)?;
    // An ordinary `axum::Router`, so you can add layers.
    let router = proxy.router();
    let stop = async { ctrl_c().await.expect("no signals") };
    proxy.serve(router, listener, stop).await?;
    Ok(())
}
```

The API that clients see is in the [root specification](../../SPEC.md#4-http-api), how it is made in the [one of this crate](SPEC.md).
