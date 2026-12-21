//! TLS transport backed by `rustls` and the operating system certificate store.
//!
//! The connector deliberately delegates server certificate verification to
//! `rustls-platform-verifier` (system trust store on Linux, Windows Cert Store,
//! and macOS Keychain) and never embeds static `webpki-roots`.

use std::fs;
use std::net::TcpStream;
use std::path::Path;
use std::sync::Arc;

use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, PrivateKeyDer, ServerName, UnixTime};
use rustls::{ClientConfig, ClientConnection, DigitallySignedStruct, SignatureScheme, StreamOwned};
use rustls_platform_verifier::{BuilderVerifierExt, ConfigVerifierExt};

use crate::transport::classify_tls_error_message;
use crate::{ClientError, TlsConnector, TlsFailureKind, TransportStream};

/// Maximum PEM file size accepted for a client certificate or private key (1 MiB).
const MAX_CLIENT_CERT_BYTES: usize = 1024 * 1024;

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

    /// Builds a connector that accepts self-signed or unknown-issuer server
    /// certificates while still using the `ring` cryptography provider.
    ///
    /// Enabled only when `[privacy] tls_policy = "accept-self-signed"` is
    /// explicitly configured by the user.
    #[must_use]
    pub fn new_accept_self_signed() -> Self {
        #[allow(deprecated)]
        // ADR-0001 pins rustls with the `ring` provider in Debian Sid.
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let verifier = Arc::new(AcceptSelfSignedVerifier(Arc::clone(&provider)));
        let config = match ClientConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
        {
            Ok(builder) => builder
                .dangerous()
                .with_custom_certificate_verifier(verifier)
                .with_no_client_auth(),
            Err(_) => ClientConfig::with_platform_verifier(),
        };
        Self {
            config: Arc::new(config),
        }
    }

    /// Builds a connector with a client certificate chain and private key for
    /// mutual TLS (used by SASL `EXTERNAL`).
    ///
    /// Server verification remains delegated to the operating system trust store.
    pub fn with_client_auth_cert(
        certs: Vec<CertificateDer<'static>>,
        key: PrivateKeyDer<'static>,
    ) -> Result<Self, ClientError> {
        if certs.is_empty() {
            return Err(ClientError::Tls(TlsFailureKind::HandshakeFailed(
                "client certificate chain is empty".to_string(),
            )));
        }
        #[allow(deprecated)]
        // ADR-0001 pins rustls with the `ring` provider in Debian Sid.
        #[allow(deprecated)]
        // ADR-0001 pins rustls with the `ring` provider in Debian Sid.
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let config = ClientConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .map_err(|err| {
                ClientError::Tls(TlsFailureKind::HandshakeFailed(format!(
                    "invalid TLS protocol versions: {err}"
                )))
            })?
            .with_platform_verifier()
            .with_client_auth_cert(certs, key)
            .map_err(|err| {
                ClientError::Tls(TlsFailureKind::HandshakeFailed(format!(
                    "invalid client TLS credentials: {err}"
                )))
            })?;
        Ok(Self {
            config: Arc::new(config),
        })
    }

    /// Loads PEM-encoded client certificate(s) and private key from disk for
    /// mutual TLS (SASL `EXTERNAL`).
    ///
    /// Key material is never logged. Files larger than 1 MiB are rejected.
    pub fn with_client_cert_pem_files(
        cert_path: &Path,
        key_path: &Path,
    ) -> Result<Self, ClientError> {
        let cert_bytes = read_bounded_pem(cert_path, "client certificate")?;
        let key_bytes = read_bounded_pem(key_path, "client private key")?;

        let mut certs = Vec::new();
        for item in CertificateDer::pem_slice_iter(&cert_bytes) {
            let cert = item.map_err(|_| {
                ClientError::Tls(TlsFailureKind::HandshakeFailed(
                    "failed to parse PEM client certificate".to_string(),
                ))
            })?;
            certs.push(cert);
        }

        let key = PrivateKeyDer::from_pem_slice(&key_bytes).map_err(|_| {
            ClientError::Tls(TlsFailureKind::HandshakeFailed(
                "failed to parse PEM client private key".to_string(),
            ))
        })?;

        Self::with_client_auth_cert(certs, key)
    }

    /// Wraps a pre-built rustls configuration (used by tests and embedders).
    #[must_use]
    pub fn from_config(config: Arc<ClientConfig>) -> Self {
        Self { config }
    }
}

fn read_bounded_pem(path: &Path, label: &str) -> Result<Vec<u8>, ClientError> {
    if path.as_os_str().is_empty() {
        return Err(ClientError::Tls(TlsFailureKind::HandshakeFailed(format!(
            "{label} path is empty"
        ))));
    }
    let meta = fs::metadata(path).map_err(|err| {
        ClientError::Tls(TlsFailureKind::HandshakeFailed(format!(
            "cannot access {label} file: {err}"
        )))
    })?;
    if meta.len() > MAX_CLIENT_CERT_BYTES as u64 {
        return Err(ClientError::Tls(TlsFailureKind::HandshakeFailed(format!(
            "{label} file exceeds maximum allowed size"
        ))));
    }
    fs::read(path).map_err(|err| {
        ClientError::Tls(TlsFailureKind::HandshakeFailed(format!(
            "cannot read {label} file: {err}"
        )))
    })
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

#[derive(Debug)]
struct AcceptSelfSignedVerifier(Arc<rustls::crypto::CryptoProvider>);

impl ServerCertVerifier for AcceptSelfSignedVerifier {
    fn verify_server_cert(
        &self,
        _end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(
            message,
            cert,
            dss,
            &self.0.signature_verification_algorithms,
        )
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(
            message,
            cert,
            dss,
            &self.0.signature_verification_algorithms,
        )
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.0.signature_verification_algorithms.supported_schemes()
    }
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

    #[test]
    fn empty_client_cert_path_is_rejected() {
        let err = RustlsConnector::with_client_cert_pem_files(Path::new(""), Path::new("key.pem"))
            .expect_err("empty cert path must fail");
        assert!(matches!(
            err,
            ClientError::Tls(TlsFailureKind::HandshakeFailed(_))
        ));
    }

    #[test]
    fn missing_client_cert_file_is_rejected() {
        let err = RustlsConnector::with_client_cert_pem_files(
            Path::new("/nonexistent/zirc-client-cert.pem"),
            Path::new("/nonexistent/zirc-client-key.pem"),
        )
        .expect_err("missing cert file must fail");
        assert!(matches!(
            err,
            ClientError::Tls(TlsFailureKind::HandshakeFailed(_))
        ));
    }
}
