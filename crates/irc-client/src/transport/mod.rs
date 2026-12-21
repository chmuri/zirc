//! Transport layer abstractions, plain TCP connector, structured TLS failure mapping,
//! and the rustls-backed [`TlsConnector`] implementation.

pub mod proxy;
pub mod tls;

use std::io::Write;
use std::net::{SocketAddr, TcpStream, ToSocketAddrs};
use std::time::Duration;

use crate::{ClientError, TlsConnector, TlsFailureKind, TransportStream};

pub use proxy::{ProxyConfig, ProxyKind, connect_via_proxy};
pub use tls::RustlsConnector;

/// Transport security mode for an IRC server connection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TlsMode {
    /// Require TLS verified against the operating system trust store.
    Tls,
    /// Allow plaintext TCP strictly for loopback addresses (tests / local bouncers).
    PlainLoopback,
    /// Allow plaintext TCP on any host (explicit user opt-in with UI warning).
    PlainInsecure,
}

/// Configuration for establishing a TCP or TLS transport connection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TransportConfig {
    /// DNS hostname or IP literal of the IRC server.
    pub host: String,
    /// TCP port (typically `6697` for TLS or `6667` for plaintext).
    pub port: u16,
    /// Security mode for the connection.
    pub tls_mode: TlsMode,
    /// Maximum time allowed for TCP connection establishment.
    pub connect_timeout: Duration,
    /// Optional socket read timeout for non-blocking shutdown polling.
    pub read_timeout: Option<Duration>,
    /// Optional socket write timeout.
    pub write_timeout: Option<Duration>,
    /// Optional SOCKS5 or HTTP `CONNECT` proxy configuration.
    pub proxy: Option<ProxyConfig>,
}

impl Default for TransportConfig {
    fn default() -> Self {
        Self {
            host: String::new(),
            port: 6697,
            tls_mode: TlsMode::Tls,
            connect_timeout: Duration::from_secs(15),
            read_timeout: Some(Duration::from_secs(5)),
            write_timeout: Some(Duration::from_secs(15)),
            proxy: None,
        }
    }
}

/// Fallback [`TlsConnector`] used when no TLS backend has been linked yet.
#[derive(Debug, Default, Clone, Copy)]
pub struct UnavailableTlsConnector;

impl TlsConnector for UnavailableTlsConnector {
    fn upgrade(
        &self,
        _stream: TcpStream,
        _server_name: &str,
    ) -> Result<Box<dyn TransportStream>, ClientError> {
        Err(ClientError::TlsBackendUnavailable)
    }
}

/// Maps a raw TLS library error message into a structured [`TlsFailureKind`]
/// suitable for localized, human-friendly UI diagnostics.
pub fn classify_tls_error_message(message: &str) -> TlsFailureKind {
    let lower = message.to_ascii_lowercase();

    if lower.contains("expired") || lower.contains("not yet valid") || lower.contains("notvalidyet")
    {
        return TlsFailureKind::CertificateExpired;
    }

    if lower.contains("unknown issuer")
        || lower.contains("unknownissuer")
        || lower.contains("self-signed")
        || lower.contains("self signed")
        || lower.contains("untrusted")
        || lower.contains("invalid peer certificate: unknown")
    {
        return TlsFailureKind::UnknownIssuer;
    }

    if lower.contains("not valid for name")
        || lower.contains("hostname mismatch")
        || lower.contains("name mismatch")
        || lower.contains("notvalidforname")
        || lower.contains("certificate name")
    {
        return TlsFailureKind::HostnameMismatch;
    }

    TlsFailureKind::HandshakeFailed(message.to_owned())
}

/// Resolves `host:port` to socket addresses using the system resolver.
pub fn resolve_addrs(host: &str, port: u16) -> Result<Vec<SocketAddr>, ClientError> {
    let addrs: Vec<SocketAddr> = (host, port).to_socket_addrs()?.collect();
    if addrs.is_empty() {
        return Err(ClientError::Io(std::io::Error::new(
            std::io::ErrorKind::NotFound,
            format!("no socket addresses resolved for {host}:{port}"),
        )));
    }
    Ok(addrs)
}

/// Establishes a [`TransportStream`] according to `config`.
///
/// For [`TlsMode::PlainLoopback`], non-loopback addresses are rejected with
/// `ErrorKind::PermissionDenied` so plaintext cannot accidentally leak over a WAN.
pub fn connect_transport(
    config: &TransportConfig,
    tls: &dyn TlsConnector,
) -> Result<Box<dyn TransportStream>, ClientError> {
    let stream = if let Some(proxy) = &config.proxy {
        connect_via_proxy(
            proxy,
            &config.host,
            config.port,
            config.connect_timeout,
            config.read_timeout,
            config.write_timeout,
        )?
    } else {
        let addrs = resolve_addrs(&config.host, config.port)?;

        let mut last_err: Option<std::io::Error> = None;
        let mut connected: Option<(TcpStream, SocketAddr)> = None;

        for addr in addrs {
            if config.tls_mode == TlsMode::PlainLoopback && !addr.ip().is_loopback() {
                return Err(ClientError::Io(std::io::Error::new(
                    std::io::ErrorKind::PermissionDenied,
                    "plain loopback mode refuses non-loopback addresses",
                )));
            }
            match TcpStream::connect_timeout(&addr, config.connect_timeout) {
                Ok(stream) => {
                    connected = Some((stream, addr));
                    break;
                }
                Err(err) => last_err = Some(err),
            }
        }

        let (stream, _addr) = connected.ok_or_else(|| {
            ClientError::Io(last_err.unwrap_or_else(|| {
                std::io::Error::new(std::io::ErrorKind::NotConnected, "failed to connect")
            }))
        })?;

        let _ = stream.set_nodelay(true);
        if let Some(timeout) = config.read_timeout {
            stream.set_read_timeout(Some(timeout))?;
        }
        if let Some(timeout) = config.write_timeout {
            stream.set_write_timeout(Some(timeout))?;
        }
        stream
    };

    match config.tls_mode {
        TlsMode::Tls => tls.upgrade(stream, &config.host),
        TlsMode::PlainLoopback | TlsMode::PlainInsecure => Ok(Box::new(stream)),
    }
}

/// Sends a raw IRC line terminated with `\r\n` over any [`Write`] stream.
pub fn write_raw_line<W: Write + ?Sized>(writer: &mut W, line: &str) -> Result<(), ClientError> {
    writer.write_all(line.as_bytes())?;
    writer.write_all(b"\r\n")?;
    writer.flush()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use irc_testkit::MockIrcServer;

    #[test]
    fn classify_tls_error_variants() {
        assert_eq!(
            classify_tls_error_message("invalid peer certificate: UnknownIssuer"),
            TlsFailureKind::UnknownIssuer
        );
        assert_eq!(
            classify_tls_error_message("certificate has expired"),
            TlsFailureKind::CertificateExpired
        );
        assert_eq!(
            classify_tls_error_message("certificate is not yet valid"),
            TlsFailureKind::CertificateExpired
        );
        assert_eq!(
            classify_tls_error_message("invalid peer certificate: NotValidForName"),
            TlsFailureKind::HostnameMismatch
        );
        assert_eq!(
            classify_tls_error_message("unexpected eof during handshake"),
            TlsFailureKind::HandshakeFailed("unexpected eof during handshake".to_owned())
        );
    }

    #[test]
    fn unavailable_tls_connector_returns_backend_unavailable() {
        let server = MockIrcServer::spawn().expect("mock server should bind");
        let config = TransportConfig {
            host: "127.0.0.1".to_owned(),
            port: server.addr().port(),
            tls_mode: TlsMode::Tls,
            connect_timeout: Duration::from_secs(2),
            read_timeout: Some(Duration::from_secs(1)),
            write_timeout: Some(Duration::from_secs(1)),
            proxy: None,
        };
        let err = match connect_transport(&config, &UnavailableTlsConnector) {
            Ok(_) => panic!("expected TlsBackendUnavailable"),
            Err(err) => err,
        };
        assert!(matches!(err, ClientError::TlsBackendUnavailable));
        server.shutdown();
    }

    #[test]
    fn plain_loopback_connects_to_mock_server() {
        let server = MockIrcServer::spawn().expect("mock server should bind");
        let config = TransportConfig {
            host: "127.0.0.1".to_owned(),
            port: server.addr().port(),
            tls_mode: TlsMode::PlainLoopback,
            connect_timeout: Duration::from_secs(2),
            read_timeout: Some(Duration::from_secs(1)),
            write_timeout: Some(Duration::from_secs(1)),
            proxy: None,
        };
        let mut stream = connect_transport(&config, &UnavailableTlsConnector)
            .expect("plain loopback should connect");
        write_raw_line(stream.as_mut(), "PING :transport-test").expect("write should succeed");
        drop(stream);
        server.shutdown();
    }

    #[test]
    fn plain_loopback_rejects_non_loopback_ip() {
        let config = TransportConfig {
            host: "203.0.113.1".to_owned(),
            port: 6667,
            tls_mode: TlsMode::PlainLoopback,
            connect_timeout: Duration::from_millis(100),
            read_timeout: None,
            write_timeout: None,
            proxy: None,
        };
        let err = match connect_transport(&config, &UnavailableTlsConnector) {
            Ok(_) => panic!("expected PermissionDenied for non-loopback"),
            Err(err) => err,
        };
        assert!(matches!(
            err,
            ClientError::Io(ref io_err) if io_err.kind() == std::io::ErrorKind::PermissionDenied
        ));
    }

    #[test]
    fn resolve_addrs_fails_for_invalid_host() {
        let result = resolve_addrs("invalid.host.example.invalid", 6697);
        assert!(matches!(result, Err(ClientError::Io(_))));
    }
}
