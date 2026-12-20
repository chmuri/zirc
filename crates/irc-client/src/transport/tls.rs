//! TLS transport backed by `rustls` and the operating system certificate store.
//!
//! The connector deliberately delegates server certificate verification to
//! `rustls-platform-verifier` (system trust store on Linux, Windows Cert Store,
//! and macOS Keychain) and never embeds static `webpki-roots`.

use std::net::TcpStream;
use std::sync::Arc;

use rustls::pki_types::ServerName;
use rustls::{ClientConfig, ClientConnection, StreamOwned};
use rustls_platform_verifier::ConfigVerifierExt;

use crate::transport::classify_tls_error_message;
use crate::{ClientError, TlsConnector, TlsFailureKind, TransportStream};

/// TLS connector that verifies peers with the operating system trust store.
#[derive(Debug, Clone)]
pub struct RustlsConnector {
    config: Arc<ClientConfig>,
}

impl RustlsConnector {
    /// Builds a connector using the platform certificate verifier and the
    /// `ring` cryptography provider.
    #[must_use]
    pub fn new() -> Self {
        Self {
            config: Arc::new(ClientConfig::with_platform_verifier()),
        }
    }

    /// Wraps a pre-built rustls configuration (used by tests and embedders).
    #[must_use]
    pub fn from_config(config: Arc<ClientConfig>) -> Self {
        Self { config }
    }
}

impl Default for RustlsConnector {
    fn default() -> Self {
        Self::new()
    }
}

impl<T: TransportStream> TransportStream for StreamOwned<ClientConnection, T> {}

impl TlsConnector for RustlsConnector {
    fn upgrade(
        &self,
        mut stream: TcpStream,
        server_name: &str,
    ) -> Result<Box<dyn TransportStream>, ClientError> {
        let name = ServerName::try_from(server_name.to_owned())
            .map_err(|_| ClientError::Tls(TlsFailureKind::HostnameMismatch))?;

        let mut connection = ClientConnection::new(Arc::clone(&self.config), name)
            .map_err(|err| map_tls_error(err.to_string()))?;

        connection
            .complete_io(&mut stream)
            .map_err(|err| map_tls_error(err.to_string()))?;

        Ok(Box::new(StreamOwned::new(connection, stream)))
    }
}

fn map_tls_error(message: String) -> ClientError {
    ClientError::Tls(classify_tls_error_message(&message))
}

#[cfg(test)]
mod tests {
    use super::*;
    use irc_testkit::MockIrcServer;
    use std::time::Duration;

    #[test]
    fn invalid_dns_name_is_reported_as_hostname_mismatch() {
        let server = MockIrcServer::spawn().expect("mock server should bind");
        let stream = TcpStream::connect(server.addr()).expect("loopback connect should succeed");
        stream
            .set_read_timeout(Some(Duration::from_millis(200)))
            .expect("read timeout should be configurable");

        let connector = RustlsConnector::new();
        let err = match connector.upgrade(stream, "not a valid dns name") {
            Ok(_) => panic!("invalid DNS name must be rejected"),
            Err(err) => err,
        };
        assert!(matches!(
            err,
            ClientError::Tls(TlsFailureKind::HostnameMismatch)
        ));
        server.shutdown();
    }
}
