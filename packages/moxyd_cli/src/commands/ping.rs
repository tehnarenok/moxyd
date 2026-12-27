use std::{
    io,
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr},
    time::Duration,
};

use moxyd_proxy::PING;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
    time::timeout,
};

use crate::{
    args::ConfigArgs,
    config,
    error::{Error, Result},
};

const PING_TIMEOUT: Duration = Duration::from_secs(3);
const OK: &[u8] = b"HTTP/1.1 200 ";

/// Every failure is code 1, also an invalid config: Docker reserves 2.
pub async fn ping(args: &ConfigArgs) -> Result<()> {
    let config = config::read(args).map_err(|err| Error::Failed(err.to_string()))?;
    let address = reachable(config.proxy.listen);
    let fail = |reason: &str| Err(Error::Failed(format!("no answer from {address}: {reason}")));
    match timeout(PING_TIMEOUT, ask(address)).await {
        Ok(Ok(true)) => Ok(()),
        Ok(Ok(false)) => fail("this is not moxyd"),
        Ok(Err(err)) => fail(&err.to_string()),
        Err(_) => fail("it took too long"),
    }
}

/// One request does not need an HTTP client.
async fn ask(address: SocketAddr) -> io::Result<bool> {
    let mut stream = TcpStream::connect(address).await?;
    let request = format!("GET {PING} HTTP/1.1\r\nHost: {address}\r\nConnection: close\r\n\r\n");
    stream.write_all(request.as_bytes()).await?;
    let mut start = [0; OK.len()];
    stream.read_exact(&mut start).await?;
    Ok(start == OK)
}

/// `0.0.0.0` means every address, and is none that one can connect to.
fn reachable(mut listen: SocketAddr) -> SocketAddr {
    match listen.ip() {
        IpAddr::V4(ip) if ip.is_unspecified() => listen.set_ip(Ipv4Addr::LOCALHOST.into()),
        IpAddr::V6(ip) if ip.is_unspecified() => listen.set_ip(Ipv6Addr::LOCALHOST.into()),
        _ => {}
    }
    listen
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn addresses() {
        for (listen, expected) in [
            ("0.0.0.0:8080", "127.0.0.1:8080"),
            ("[::]:80", "[::1]:80"),
            ("10.0.0.1:80", "10.0.0.1:80"),
            ("127.0.0.1:80", "127.0.0.1:80"),
        ] {
            let address = reachable(listen.parse().unwrap());
            assert_eq!(address.to_string(), expected);
        }
    }
}
