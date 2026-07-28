//! TCP, TLS, HTTP and UDP probers (new connection or datagram per sample).

use std::{net::SocketAddr, sync::Arc, time::Instant};

use tokio::{
    io::{AsyncReadExt as _, AsyncWriteExt as _},
    net::{TcpStream, UdpSocket},
    time::timeout,
};
use tokio_rustls::{
    TlsConnector,
    rustls::{ClientConfig, RootCertStore, pki_types::ServerName},
};

use crate::{DEFAULT_TIMEOUT, ProbeError, elapsed_ns};

/// Measures the time to complete a TCP three-way handshake.
pub(crate) async fn tcp_connect_ns(addr: SocketAddr) -> Result<u64, ProbeError> {
    let start = Instant::now();
    let stream = timeout(DEFAULT_TIMEOUT, TcpStream::connect(addr))
        .await
        .map_err(|_| ProbeError::Timeout(DEFAULT_TIMEOUT))??;
    let elapsed = elapsed_ns(start);
    stream.set_nodelay(true)?;
    drop(stream);
    Ok(elapsed)
}

/// Builds a rustls client configuration trusting the webpki root store.
pub(crate) fn tls_config() -> Arc<ClientConfig> {
    let mut roots = RootCertStore::empty();
    roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    Arc::new(ClientConfig::builder().with_root_certificates(roots).with_no_client_auth())
}

/// Measures TCP connect and TLS handshake separately; returns
/// `(tcp_ns, tls_ns)` where `tls_ns` covers only the handshake.
pub(crate) async fn tls_handshake_ns(
    host: &str,
    addr: SocketAddr,
    config: Arc<ClientConfig>,
) -> Result<(u64, u64), ProbeError> {
    let tcp_start = Instant::now();
    let stream = timeout(DEFAULT_TIMEOUT, TcpStream::connect(addr))
        .await
        .map_err(|_| ProbeError::Timeout(DEFAULT_TIMEOUT))??;
    let tcp_ns = elapsed_ns(tcp_start);
    stream.set_nodelay(true)?;

    let server_name =
        ServerName::try_from(host.to_string()).map_err(|e| ProbeError::Tls(e.to_string()))?;
    let connector = TlsConnector::from(config);
    let tls_start = Instant::now();
    let tls_stream = timeout(DEFAULT_TIMEOUT, connector.connect(server_name, stream))
        .await
        .map_err(|_| ProbeError::Timeout(DEFAULT_TIMEOUT))?
        .map_err(|e| ProbeError::Tls(e.to_string()))?;
    let tls_ns = elapsed_ns(tls_start);
    drop(tls_stream);
    Ok((tcp_ns, tls_ns))
}

/// Measures HTTP GET time-to-first-byte over a fresh TCP (or TLS) stream.
///
/// The timer starts immediately before the request bytes are written and
/// stops when the first response byte arrives, mirroring how exchanges
/// see REST request latency.
pub(crate) async fn http_ttfb_ns(
    host: &str,
    addr: SocketAddr,
    path: &str,
    tls: bool,
    config: Arc<ClientConfig>,
) -> Result<u64, ProbeError> {
    let request =
        format!("GET {path} HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\nAccept: */*\r\n\r\n");
    let stream = timeout(DEFAULT_TIMEOUT, TcpStream::connect(addr))
        .await
        .map_err(|_| ProbeError::Timeout(DEFAULT_TIMEOUT))??;
    stream.set_nodelay(true)?;

    let mut first = [0_u8; 1];
    if tls {
        let server_name =
            ServerName::try_from(host.to_string()).map_err(|e| ProbeError::Tls(e.to_string()))?;
        let connector = TlsConnector::from(config);
        let mut tls_stream = timeout(DEFAULT_TIMEOUT, connector.connect(server_name, stream))
            .await
            .map_err(|_| ProbeError::Timeout(DEFAULT_TIMEOUT))?
            .map_err(|e| ProbeError::Tls(e.to_string()))?;
        let start = Instant::now();
        tls_stream.write_all(request.as_bytes()).await?;
        tls_stream.flush().await?;
        let read = timeout(DEFAULT_TIMEOUT, tls_stream.read(&mut first))
            .await
            .map_err(|_| ProbeError::Timeout(DEFAULT_TIMEOUT))??;
        if read == 0 {
            return Err(ProbeError::Protocol("empty http response".to_string()));
        }
        Ok(elapsed_ns(start))
    } else {
        let mut stream = stream;
        let start = Instant::now();
        stream.write_all(request.as_bytes()).await?;
        stream.flush().await?;
        let read = timeout(DEFAULT_TIMEOUT, stream.read(&mut first))
            .await
            .map_err(|_| ProbeError::Timeout(DEFAULT_TIMEOUT))??;
        if read == 0 {
            return Err(ProbeError::Protocol("empty http response".to_string()));
        }
        Ok(elapsed_ns(start))
    }
}

/// Measures a UDP echo round-trip with a sequence + timestamp payload.
pub(crate) async fn udp_rtt_ns(
    socket: &UdpSocket,
    seq: u64,
    time_ns: u64,
) -> Result<u64, ProbeError> {
    let mut payload = [0_u8; 16];
    payload[..8].copy_from_slice(&seq.to_be_bytes());
    payload[8..].copy_from_slice(&time_ns.to_be_bytes());

    let mut reply = [0_u8; 16];
    let start = Instant::now();
    socket.send(&payload).await?;
    loop {
        let len = timeout(DEFAULT_TIMEOUT, socket.recv(&mut reply))
            .await
            .map_err(|_| ProbeError::Timeout(DEFAULT_TIMEOUT))??;
        // Discard stale replies from earlier iterations.
        if len == 16 && reply[..8] == payload[..8] {
            return Ok(elapsed_ns(start));
        }
    }
}
