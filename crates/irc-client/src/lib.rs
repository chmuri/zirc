//! Threaded IRCv3 network engine using pure `std::thread`, `std::net::TcpStream`,
//! and bounded channels — intentionally free of `tokio`.
//!
//! External TLS crates (`rustls` + `rustls-platform-verifier`) are isolated behind
//! [`TlsConnector`] and remain unpinned until Stage 0 (Gate 0) closes.

#![forbid(unsafe_code)]

pub mod batcher;
pub mod cap;
pub mod engine;
pub mod rate_limit;
pub mod reconnect;
pub mod sasl;
pub mod session;
pub mod transport;
pub mod watchdog;

pub use engine::{
    ConfigSink, Engine, EngineHooks, EngineLogRecord, EngineServerConfig, ExportSink, LogSink,
    PlaybackCursorSink,
};

use std::fmt;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::time::Duration;

/// Structured TLS failure classification for human-friendly UI diagnostics.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TlsFailureKind {
    /// Server certificate was signed by an untrusted or unknown CA.
    UnknownIssuer,
    /// Server certificate has expired or is not yet valid.
    CertificateExpired,
    /// Server certificate does not match the requested hostname.
    HostnameMismatch,
    /// Protocol or handshake failure.
    HandshakeFailed(String),
}

/// Errors returned by the network transport and IRC client engine.
#[derive(Debug)]
pub enum ClientError {
    /// Underlying socket or DNS error.
    Io(std::io::Error),
    /// TLS verification or handshake failure.
    Tls(TlsFailureKind),
    /// TLS was requested before a TLS backend was wired in Stage 4A.
    TlsBackendUnavailable,
    /// Protocol framing error.
    Proto(irc_proto::ProtoError),
}

impl fmt::Display for ClientError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(err) => write!(f, "network I/O error: {err}"),
            Self::Tls(kind) => write!(f, "TLS error: {kind:?}"),
            Self::TlsBackendUnavailable => {
                f.write_str("TLS backend not yet enabled (awaiting Gate 0 / Stage 4A)")
            }
            Self::Proto(err) => write!(f, "IRC protocol error: {err}"),
        }
    }
}

impl std::error::Error for ClientError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(err) => Some(err),
            Self::Proto(err) => Some(err),
            Self::Tls(_) | Self::TlsBackendUnavailable => None,
        }
    }
}

impl From<std::io::Error> for ClientError {
    fn from(value: std::io::Error) -> Self {
        Self::Io(value)
    }
}

impl From<irc_proto::ProtoError> for ClientError {
    fn from(value: irc_proto::ProtoError) -> Self {
        Self::Proto(value)
    }
}

/// Bidirectional byte stream abstraction implemented by plain TCP (testing) and TLS streams.
pub trait TransportStream: Read + Write + Send {}

impl TransportStream for TcpStream {}

/// Abstraction boundary isolating TLS implementation details (ADR-0001).
pub trait TlsConnector: Send + Sync {
    /// Wraps an established TCP stream with TLS and verifies the server certificate against
    /// the operating system trust store.
    fn upgrade(
        &self,
        stream: TcpStream,
        server_name: &str,
    ) -> Result<Box<dyn TransportStream>, ClientError>;
}

/// Plain TCP loopback connector used for offline integration tests with `irc-testkit`.
#[derive(Debug, Default, Clone, Copy)]
pub struct PlainTcpConnector {
    /// Connection establishment timeout.
    pub connect_timeout: Duration,
}

impl PlainTcpConnector {
    /// Connects directly to a resolved socket address without TLS (loopback tests / explicit opt-in).
    pub fn connect_plain(&self, addr: SocketAddr) -> Result<TcpStream, ClientError> {
        let stream = TcpStream::connect_timeout(&addr, self.connect_timeout)?;
        Ok(stream)
    }
}

/// Default client engine tuning parameters.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EngineConfig {
    /// Maximum buffered outbound commands per server before backpressure applies.
    pub outbound_queue_capacity: usize,
    /// Coalescing window before waking the UI thread.
    pub event_batch_window: Duration,
    /// Idle interval before sending a keep-alive `PING`.
    pub ping_idle_interval: Duration,
    /// Maximum wait for `PONG` before declaring a half-open connection dead.
    pub ping_timeout: Duration,
    /// Active visual theme used for WCAG-safe colors in message payloads.
    pub theme: irc_core::irc_format::ThemeId,
    /// Whether the bounded raw protocol log ring buffer captures lines at startup.
    ///
    /// Mirrors persisted `[advanced] raw_log`; runtime toggles arrive through
    /// `Command::UpdateConfig`.
    pub raw_log: bool,
    /// Whether TLS connections accept self-signed or unknown-issuer certificates.
    ///
    /// Mirrors persisted `[privacy] tls_policy = "accept-self-signed"`. Defaults
    /// to `false` (strict OS trust store verification).
    pub accept_self_signed_tls: bool,
}

impl Default for EngineConfig {
    fn default() -> Self {
        Self {
            outbound_queue_capacity: 256,
            event_batch_window: Duration::from_millis(16),
            ping_idle_interval: Duration::from_secs(90),
            ping_timeout: Duration::from_secs(30),
            theme: irc_core::irc_format::ThemeId::ModernDark,
            raw_log: false,
            accept_self_signed_tls: false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use irc_testkit::MockIrcServer;

    #[test]
    fn plain_connector_reaches_loopback_mock_server() {
        let server = MockIrcServer::spawn().expect("loopback mock server should bind");
        let connector = PlainTcpConnector {
            connect_timeout: Duration::from_secs(2),
        };
        let mut stream = connector
            .connect_plain(server.addr())
            .expect("should connect to 127.0.0.1 mock server");
        stream
            .write_all(b"PING :smoke\r\n")
            .expect("write should succeed");
        drop(stream);
        server.shutdown();
    }
}
