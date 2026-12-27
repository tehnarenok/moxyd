//! SIGTERM and SIGINT.

use tokio::signal::unix::{Signal, SignalKind, signal};

use crate::error::{Error, Result};

pub struct Signals {
    terminate: Signal,
    interrupt: Signal,
}

impl Signals {
    /// From now on they no longer end the process. Without a handler, process 1
    /// of a container would ignore SIGTERM.
    pub fn new() -> Result<Self> {
        let listen =
            |kind| signal(kind).map_err(|err| Error::failed("cannot listen to signals", &err));
        Ok(Self {
            terminate: listen(SignalKind::terminate())?,
            interrupt: listen(SignalKind::interrupt())?,
        })
    }

    /// Also returns one that has arrived since the last call.
    pub async fn next(&mut self) {
        tokio::select! {
            _ = self.terminate.recv() => {}
            _ = self.interrupt.recv() => {}
        }
    }
}
