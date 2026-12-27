use std::{
    future::Future,
    io::{self, IoSlice},
    pin::Pin,
    task::{Context, Poll, ready},
    time::Duration,
};

use tokio::{
    io::{AsyncRead, AsyncWrite, ReadBuf},
    net::TcpStream,
    time::{Instant, Sleep, sleep},
};

use super::head::Arrived;

/// A connection that fails if the client reads nothing for some time. Otherwise
/// such clients could hold the memory of their responses forever.
///
/// It fails only while a write is waiting, so it does not matter how long a
/// response takes to be made.
pub struct Socket {
    stream: TcpStream,
    idle_timeout: Duration,
    /// Accepted by the system, which is not yet received by the client.
    written: u64,
    /// Since a write had to wait, until the client receives something.
    stall: Option<Stall>,
    arrived: Arrived,
}

struct Stall {
    /// How much the client had received when the timer started.
    received: u64,
    timer: Pin<Box<Sleep>>,
}

impl Socket {
    pub fn new(stream: TcpStream, idle_timeout: Duration, arrived: Arrived) -> Self {
        // Only makes small responses slower if it fails.
        let _ = stream.set_nodelay(true);
        Self {
            stream,
            idle_timeout,
            written: 0,
            stall: None,
            arrived,
        }
    }

    /// Bytes that the client has acknowledged. What the system accepts says
    /// nothing about the client: Linux makes its own buffer larger and larger.
    fn received(&self) -> u64 {
        self.written.saturating_sub(unacknowledged(&self.stream))
    }

    /// `written` is the result of a write.
    fn watch(
        &mut self,
        cx: &mut Context<'_>,
        written: Poll<io::Result<usize>>,
    ) -> Poll<io::Result<usize>> {
        if let Poll::Ready(result) = written {
            self.written += *result.as_ref().unwrap_or(&0) as u64;
            // The timer goes on if only the system took something.
            if self
                .stall
                .as_ref()
                .is_some_and(|stall| self.received() > stall.received)
            {
                self.stall = None;
            }
            return Poll::Ready(result);
        }

        let received = self.received();
        let idle_timeout = self.idle_timeout;
        let stall = self.stall.get_or_insert_with(|| Stall {
            received,
            timer: Box::pin(sleep(idle_timeout)),
        });
        loop {
            ready!(stall.timer.as_mut().poll(cx));
            if received <= stall.received {
                return Poll::Ready(Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "the client stopped reading",
                )));
            }
            // It reads, but too slowly for the system to accept more.
            stall.received = received;
            stall.timer.as_mut().reset(Instant::now() + idle_timeout);
        }
    }
}

/// Bytes in the buffer of the system, sent or not, that the client has not
/// acknowledged.
#[cfg(any(target_os = "linux", target_os = "android", target_vendor = "apple"))]
fn unacknowledged(stream: &TcpStream) -> u64 {
    use std::os::fd::AsRawFd;

    let fd = stream.as_raw_fd();
    let mut count: libc::c_int = 0;
    // SAFETY: the descriptor is open as long as `stream` lives, and the call
    // writes one `c_int` into `count`.
    #[cfg(any(target_os = "linux", target_os = "android"))]
    let result = unsafe { libc::ioctl(fd, libc::TIOCOUTQ, &raw mut count) };
    // SAFETY: as above, and `len` is the size of `count`.
    #[cfg(target_vendor = "apple")]
    let result = unsafe {
        let mut len = size_of::<libc::c_int>() as libc::socklen_t;
        let value = (&raw mut count).cast();
        libc::getsockopt(fd, libc::SOL_SOCKET, libc::SO_NWRITE, value, &raw mut len)
    };
    match result {
        0 => count.try_into().unwrap_or(0),
        _ => 0,
    }
}

/// Unknown here, so everything that the system accepts counts as received. A
/// client that stopped is then disconnected later.
#[cfg(not(any(target_os = "linux", target_os = "android", target_vendor = "apple")))]
fn unacknowledged(_: &TcpStream) -> u64 {
    0
}

impl AsyncRead for Socket {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let before = buf.filled().len();
        let result = Pin::new(&mut self.stream).poll_read(cx, buf);
        if buf.filled().len() > before {
            self.arrived.set();
        }
        result
    }
}

impl AsyncWrite for Socket {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        let written = Pin::new(&mut self.stream).poll_write(cx, buf);
        self.watch(cx, written)
    }

    fn poll_write_vectored(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        bufs: &[IoSlice<'_>],
    ) -> Poll<io::Result<usize>> {
        let written = Pin::new(&mut self.stream).poll_write_vectored(cx, bufs);
        self.watch(cx, written)
    }

    fn is_write_vectored(&self) -> bool {
        self.stream.is_write_vectored()
    }

    /// Does not wait, like `poll_shutdown`: a TCP stream has no buffer here.
    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.stream).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.stream).poll_shutdown(cx)
    }
}
