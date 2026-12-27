//! Connections, and their end.

mod head;
mod socket;

use std::{future::Future, io, pin::pin, time::Duration};

use axum::Router;
use hyper::server::conn::http1;
use hyper_util::{rt::TokioIo, service::TowerToHyperService};
use tokio::{
    net::{TcpListener, TcpStream},
    sync::watch,
    task::JoinSet,
    time::{Instant, sleep, timeout_at},
};

use self::{
    head::{Arrived, HeadTimer, IDLE_TIMEOUT},
    socket::Socket,
};
use crate::Shared;

/// After a failure that is not the fault of one connection, such as too many
/// open files.
const ACCEPT_PAUSE: Duration = Duration::from_secs(1);

pub async fn serve(
    shared: &Shared,
    router: Router,
    listener: TcpListener,
    stop: impl Future<Output = ()>,
) {
    // Becomes `true` once.
    let stopping = watch::Sender::new(false);
    let mut connections = JoinSet::new();
    let mut stop = pin!(stop);
    loop {
        tokio::select! {
            () = &mut stop => break,
            stream = accept(&listener) => {
                let idle_timeout = shared.config.response_idle_timeout;
                let connection = connection(stream, idle_timeout, router.clone(), stopping.subscribe());
                connections.spawn(connection);
            }
            // Otherwise finished ones would be kept until the shutdown.
            Some(_) = connections.join_next() => {}
        }
    }

    let deadline = Instant::now() + shared.config.shutdown_timeout;
    stopping.send_replace(true);
    drop(listener);

    let finished = async { while connections.join_next().await.is_some() {} };
    let _ = timeout_at(deadline, finished).await;
    shared
        .core
        .shutdown(deadline.saturating_duration_since(Instant::now()))
        .await;

    while connections.try_join_next().is_some() {}
    if !connections.is_empty() {
        tracing::warn!(count = connections.len(), "closed connections in use");
    }
    connections.shutdown().await;
}

async fn accept(listener: &TcpListener) -> TcpStream {
    use io::ErrorKind::{ConnectionAborted, ConnectionRefused, ConnectionReset};

    loop {
        match listener.accept().await {
            Ok((stream, _)) => return stream,
            // The client went away before it was its turn.
            Err(err)
                if matches!(
                    err.kind(),
                    ConnectionAborted | ConnectionRefused | ConnectionReset
                ) => {}
            Err(err) => {
                log_accept_failure(&err);
                sleep(ACCEPT_PAUSE).await;
            }
        }
    }
}

/// Not inline: a `dyn Error` must not live across an `await`.
fn log_accept_failure(err: &io::Error) {
    let error = err as &dyn std::error::Error;
    tracing::error!(error, "cannot accept connections");
}

/// HTTP/1.1 only: with HTTP/2, one slow stream could not be recognised by
/// watching the socket.
async fn connection(
    stream: TcpStream,
    idle_timeout: Duration,
    router: Router,
    mut stopping: watch::Receiver<bool>,
) {
    let arrived = Arrived::default();
    let socket = Socket::new(stream, idle_timeout, arrived.clone());
    let connection = http1::Builder::new()
        .timer(HeadTimer::new(arrived))
        .header_read_timeout(IDLE_TIMEOUT)
        .serve_connection(TokioIo::new(socket), TowerToHyperService::new(router));
    let mut connection = pin!(connection);

    let result = tokio::select! {
        result = &mut connection => result,
        () = async { drop(stopping.wait_for(|stopping| *stopping).await) } => {
            // Closes it now if it is idle, otherwise after the response.
            connection.as_mut().graceful_shutdown();
            connection.await
        }
    };
    if let Err(err) = result {
        // Normal: clients go away, or are too slow.
        let error = &err as &dyn std::error::Error;
        tracing::debug!(error, "a connection failed");
    }
}
