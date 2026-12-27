use std::pin::pin;

use axum::{Router, middleware};
use moxyd_core::Core;
use moxyd_proxy::Proxy;
use tokio::{net::TcpListener, sync::oneshot};

use crate::{
    args::ConfigArgs,
    config,
    error::{Error, Result},
    requests,
    signals::Signals,
    telemetry::Telemetry,
};

/// Everything that is needed to accept requests.
struct Ready {
    proxy: Proxy,
    router: Router,
    listener: TcpListener,
}

pub async fn serve(args: &ConfigArgs) -> Result<()> {
    let mut signals = Signals::new()?;
    let mut telemetry = None;

    let prepared = tokio::select! {
        biased;
        () = signals.next() => return Ok(()),
        prepared = prepare(args, &mut telemetry) => prepared,
    };
    let result = match prepared {
        Ok(ready) => run(ready, &mut signals).await,
        Err(err) => {
            tracing::error!("cannot start: {err}");
            Err(err)
        }
    };

    if let Some(telemetry) = telemetry
        // After a second signal nobody wants to wait.
        && !matches!(result, Ok(Stopped::AtOnce))
    {
        tokio::select! {
            () = telemetry.finish() => {}
            () = signals.next() => return result.and(Err(stopped_at_once())),
        }
    }
    match result? {
        Stopped::Finished => Ok(()),
        Stopped::AtOnce => Err(stopped_at_once()),
    }
}

enum Stopped {
    Finished,
    AtOnce,
}

fn stopped_at_once() -> Error {
    Error::Failed("stopped at once by a second signal".into())
}

/// `telemetry` is an argument, so that it is also there if a later step fails.
async fn prepare(args: &ConfigArgs, telemetry: &mut Option<Telemetry>) -> Result<Ready> {
    let config = config::read(args)?;
    *telemetry = Some(Telemetry::start()?);

    let core = Core::new(config.core)?;
    core.prepare().await?;

    let listen = config.proxy.listen;
    let buckets = config.proxy.buckets.len();
    let proxy = Proxy::new(core, config.proxy)?;
    let router = proxy.router().layer(middleware::from_fn(requests::observe));

    // Last, so that `/ping` never answers before everything is ready.
    let fail = |err| Error::failed(&format!("cannot listen at {listen}"), &err);
    let listener = TcpListener::bind(listen).await.map_err(fail)?;
    let address = listener.local_addr().map_err(fail)?;
    let version = env!("CARGO_PKG_VERSION");
    tracing::info!(version, %address, buckets, "moxyd is ready");

    Ok(Ready {
        proxy,
        router,
        listener,
    })
}

/// Until a signal, and then until everything is finished.
async fn run(ready: Ready, signals: &mut Signals) -> Result<Stopped> {
    let Ready {
        proxy,
        router,
        listener,
    } = ready;
    let (stop, stopped) = oneshot::channel::<()>();
    let mut serving = pin!(proxy.serve(router, listener, async {
        let _ = stopped.await;
    }));

    tokio::select! {
        // Not before `stop`, but if it ever does, there is nothing to wait for.
        result = &mut serving => result?,
        () = signals.next() => {
            tracing::info!("stopping, a second signal does it at once");
            let _ = stop.send(());
            tokio::select! {
                result = &mut serving => result?,
                () = signals.next() => return Ok(Stopped::AtOnce),
            }
        }
    }
    tracing::info!("moxyd has stopped");
    Ok(Stopped::Finished)
}
