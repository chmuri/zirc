//! IRCv3 SASL authentication (`PLAIN`, `EXTERNAL`) with pure-`std` RFC 4648 Base64.
//!
//! Secrets are always redacted in `Debug` output and never logged.

use std::fmt;
use std::num::NonZeroU32;

use ring::rand::{SecureRandom, SystemRandom};
use ring::{digest, hmac, pbkdf2};

/// Maximum payload bytes per `AUTHENTICATE` chunk defined by IRCv3 SASL.
pub const SASL_CHUNK_SIZE: usize = 400;

const BASE64_TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

/// Supported SASL mechanisms.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SaslMechanism {
    /// RFC 4616 `PLAIN` mechanism (over TLS).
    Plain,
    /// TLS client certificate `EXTERNAL` mechanism.
    External,
    /// RFC 7677 `SCRAM-SHA-256` mechanism backed by `ring` (ADR-0005).
    ScramSha256,
}

impl SaslMechanism {
    /// Returns the IRC wire name for this mechanism.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Plain => "PLAIN",
            Self::External => "EXTERNAL",
            Self::ScramSha256 => "SCRAM-SHA-256",
        }
    }

    /// Parses an IRC SASL mechanism name (case-insensitive).
    #[must_use]
    pub fn parse(name: &str) -> Option<Self> {
        match name.trim().to_ascii_uppercase().as_str() {
            "PLAIN" => Some(Self::Plain),
            "EXTERNAL" => Some(Self::External),
            "SCRAM-SHA-256" => Some(Self::ScramSha256),
            _ => None,
        }
    }
}

/// SASL credentials with redacted `Debug` implementation.
#[derive(Clone, PartialEq, Eq)]
pub struct SaslCredentials {
    /// Authorization/authentication identity (typically the account name).
    pub username: String,
    /// Secret password for `PLAIN` authentication (unused for `EXTERNAL`).
    pub password: String,
}

impl fmt::Debug for SaslCredentials {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SaslCredentials")
            .field("username", &self.username)
            .field("password", &"[REDACTED]")
            .finish()
    }
}

/// Outcome returned by [`SaslClient`] while handling SASL server messages.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SaslAction {
    /// Send the given `AUTHENTICATE ...` lines.
    Send(Vec<String>),
    /// Authentication succeeded (`903 RPL_SASLSUCCESS`).
    Succeeded,
    /// Authentication failed, but `sasl_required` is `false`.
    FailedContinue,
    /// Authentication failed and `sasl_required` is `true` — caller must disconnect.
    FailedDisconnect {
        /// Numeric reply code (e.g., `904`, `905`, `906`).
        code: u16,
    },
    /// Server reported available mechanisms (`908 RPL_SASLMECHS`).
    AvailableMechanisms(Vec<String>),
}

/// Stateful SASL authenticator for a single connection.
#[derive(Debug, Clone)]
pub struct SaslClient {
    mechanism: SaslMechanism,
    credentials: Option<SaslCredentials>,
    sasl_required: bool,
}

impl SaslClient {
    /// Creates a new SASL client.
    #[must_use]
    pub fn new(
        mechanism: SaslMechanism,
        credentials: Option<SaslCredentials>,
        sasl_required: bool,
    ) -> Self {
        Self {
            mechanism,
            credentials,
            sasl_required,
        }
    }

    /// Returns the initial `AUTHENTICATE <MECH>` line.
    #[must_use]
    pub fn start(&self) -> String {
        format!("AUTHENTICATE {}", self.mechanism.as_str())
    }

    /// Handles `AUTHENTICATE +` from the server by emitting the encoded payload chunks.
    pub fn handle_challenge(&self, payload: &str) -> SaslAction {
        if payload != "+" {
            return SaslAction::FailedContinue;
        }

        match self.mechanism {
            SaslMechanism::External => SaslAction::Send(vec!["AUTHENTICATE +".to_string()]),
            SaslMechanism::ScramSha256 => {
                let Some(creds) = &self.credentials else {
                    return self.failure(904);
                };
                let Ok(nonce) = generate_scram_nonce() else {
                    return self.failure(904);
                };
                let msg = scram_client_first_message(&creds.username, &nonce);
                let encoded = base64_encode(msg.as_bytes());
                let chunks = chunk_sasl_payload(&encoded);
                SaslAction::Send(
                    chunks
                        .into_iter()
                        .map(|c| format!("AUTHENTICATE {c}"))
                        .collect(),
                )
            }
            SaslMechanism::Plain => {
                let Some(creds) = &self.credentials else {
                    return self.failure(904);
                };
                let raw = format!("\0{}\0{}", creds.username, creds.password);
                let encoded = base64_encode(raw.as_bytes());
                let chunks = chunk_sasl_payload(&encoded);
                SaslAction::Send(
                    chunks
                        .into_iter()
                        .map(|c| format!("AUTHENTICATE {c}"))
                        .collect(),
                )
            }
        }
    }

    /// Handles IRCv3 SASL numeric replies (`903`, `904`, `905`, `906`, `908`).
    pub fn handle_numeric(&self, code: u16, params: &[&str]) -> Option<SaslAction> {
        match code {
            903 => Some(SaslAction::Succeeded),
            904..=906 => Some(self.failure(code)),
            908 => {
                let mechs = params
                    .get(1)
                    .map(|list| {
                        list.split(',')
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .map(ToOwned::to_owned)
                            .collect()
                    })
                    .unwrap_or_default();
                Some(SaslAction::AvailableMechanisms(mechs))
            }
            _ => None,
        }
    }

    fn failure(&self, code: u16) -> SaslAction {
        if self.sasl_required {
            SaslAction::FailedDisconnect { code }
        } else {
            SaslAction::FailedContinue
        }
    }
}

/// Splits a Base64-encoded SASL payload into 400-byte chunks.
///
/// Per IRCv3 SASL specification, when the payload length is an exact multiple
/// of 400 bytes, a trailing `"+"` chunk is appended to terminate the exchange.
#[must_use]
pub fn chunk_sasl_payload(encoded: &str) -> Vec<String> {
    if encoded.is_empty() {
        return vec!["+".to_string()];
    }
    let bytes = encoded.as_bytes();
    let mut chunks = Vec::with_capacity(bytes.len() / SASL_CHUNK_SIZE + 1);
    for slice in bytes.chunks(SASL_CHUNK_SIZE) {
        chunks.push(String::from_utf8_lossy(slice).into_owned());
    }
    if bytes.len() % SASL_CHUNK_SIZE == 0 {
        chunks.push("+".to_string());
    }
    chunks
}

/// Encodes bytes using standard RFC 4648 Base64 with `=` padding.
#[must_use]
pub fn base64_encode(input: &[u8]) -> String {
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b0 = u32::from(chunk[0]);
        let b1 = if chunk.len() > 1 {
            u32::from(chunk[1])
        } else {
            0
        };
        let b2 = if chunk.len() > 2 {
            u32::from(chunk[2])
        } else {
            0
        };
        let triple = (b0 << 16) | (b1 << 8) | b2;

        out.push(BASE64_TABLE[((triple >> 18) & 0x3F) as usize] as char);
        out.push(BASE64_TABLE[((triple >> 12) & 0x3F) as usize] as char);
        if chunk.len() > 1 {
            out.push(BASE64_TABLE[((triple >> 6) & 0x3F) as usize] as char);
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(BASE64_TABLE[(triple & 0x3F) as usize] as char);
        } else {
            out.push('=');
        }
    }
    out
}

/// Decodes standard RFC 4648 Base64 with `=` padding.
#[must_use]
pub fn base64_decode(input: &str) -> Option<Vec<u8>> {
    let bytes = input.as_bytes();
    if bytes.len() % 4 != 0 {
        return None;
    }
    let mut out = Vec::with_capacity(bytes.len() / 4 * 3);
    for chunk in bytes.chunks(4) {
        let a = decode_b64_char(chunk[0])?;
        let b = decode_b64_char(chunk[1])?;
        out.push((a << 2) | (b >> 4));

        if chunk[2] != b'=' {
            let c = decode_b64_char(chunk[2])?;
            out.push((b << 4) | (c >> 2));
            if chunk[3] != b'=' {
                let d = decode_b64_char(chunk[3])?;
                out.push((c << 6) | d);
            }
        } else if chunk[3] != b'=' {
            return None;
        }
    }
    Some(out)
}

fn decode_b64_char(c: u8) -> Option<u8> {
    match c {
        b'A'..=b'Z' => Some(c - b'A'),
        b'a'..=b'z' => Some(c - b'a' + 26),
        b'0'..=b'9' => Some(c - b'0' + 52),
        b'+' => Some(62),
        b'/' => Some(63),
        _ => None,
    }
}

/// Escapes `=` and `,` in a SCRAM username per RFC 5802 §5.1.
#[must_use]
pub fn scram_escape_username(username: &str) -> String {
    username.replace('=', "=3D").replace(',', "=2C")
}

/// Generates a Base64-encoded 18-byte CSPRNG nonce for SCRAM-SHA-256.
pub fn generate_scram_nonce() -> Result<String, &'static str> {
    let mut bytes = [0u8; 18];
    SystemRandom::new()
        .fill(&mut bytes)
        .map_err(|_| "CSPRNG failure")?;
    Ok(base64_encode(&bytes))
}

/// Formats the RFC 5802 / RFC 7677 client-first-message (`n,,n=<user>,r=<nonce>`).
#[must_use]
pub fn scram_client_first_message(username: &str, client_nonce: &str) -> String {
    format!("n,,n={},r={client_nonce}", scram_escape_username(username))
}

/// Result of computing the SCRAM-SHA-256 client-final-message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScramClientFinal {
    /// Wire `client-final-message` to send Base64-encoded to the server.
    pub message: String,
    /// Expected `ServerSignature` bytes (`v=<base64>`) to verify `server-final`.
    pub expected_server_signature: [u8; 32],
}

/// Computes the RFC 7677 `SCRAM-SHA-256` `client-final-message` and expected
/// `ServerSignature` from `client-first-bare`, `server-first-message`, and password.
#[must_use]
pub fn scram_sha256_client_final(
    client_first_bare: &str,
    server_first: &str,
    client_nonce: &str,
    password: &str,
) -> Option<ScramClientFinal> {
    let mut combined_nonce = None;
    let mut salt_b64 = None;
    let mut iterations = None;

    for part in server_first.split(',') {
        if let Some(v) = part.strip_prefix("r=") {
            combined_nonce = Some(v);
        } else if let Some(v) = part.strip_prefix("s=") {
            salt_b64 = Some(v);
        } else if let Some(v) = part.strip_prefix("i=") {
            iterations = v.parse::<u32>().ok().and_then(NonZeroU32::new);
        }
    }

    let combined_nonce = combined_nonce?;
    if !combined_nonce.starts_with(client_nonce) || combined_nonce.len() <= client_nonce.len() {
        return None;
    }
    let salt = base64_decode(salt_b64?)?;
    let iter = iterations?;

    // SaltedPassword := Hi(Normalize(password), salt, i)
    let mut salted_password = [0u8; 32];
    pbkdf2::derive(
        pbkdf2::PBKDF2_HMAC_SHA256,
        iter,
        &salt,
        password.as_bytes(),
        &mut salted_password,
    );

    // ClientKey := HMAC(SaltedPassword, "Client Key")
    let sp_key = hmac::Key::new(hmac::HMAC_SHA256, &salted_password);
    let client_key = hmac::sign(&sp_key, b"Client Key");
    // StoredKey := H(ClientKey)
    let stored_key = digest::digest(&digest::SHA256, client_key.as_ref());

    // AuthMessage := client-first-message-bare + "," + server-first-message + "," + client-final-message-without-proof
    let final_without_proof = format!("c=biws,r={combined_nonce}");
    let auth_message = format!("{client_first_bare},{server_first},{final_without_proof}");

    // ClientSignature := HMAC(StoredKey, AuthMessage)
    let stored_hmac_key = hmac::Key::new(hmac::HMAC_SHA256, stored_key.as_ref());
    let client_sig = hmac::sign(&stored_hmac_key, auth_message.as_bytes());

    // ClientProof := ClientKey XOR ClientSignature
    let mut proof = [0u8; 32];
    for ((out, ck), cs) in proof
        .iter_mut()
        .zip(client_key.as_ref().iter())
        .zip(client_sig.as_ref().iter())
    {
        *out = ck ^ cs;
    }

    // ServerKey := HMAC(SaltedPassword, "Server Key")
    let server_key = hmac::sign(&sp_key, b"Server Key");
    // ServerSignature := HMAC(ServerKey, AuthMessage)
    let server_hmac_key = hmac::Key::new(hmac::HMAC_SHA256, server_key.as_ref());
    let server_sig_tag = hmac::sign(&server_hmac_key, auth_message.as_bytes());
    let mut expected_server_signature = [0u8; 32];
    expected_server_signature.copy_from_slice(server_sig_tag.as_ref());

    let message = format!("{final_without_proof},p={}", base64_encode(&proof));
    Some(ScramClientFinal {
        message,
        expected_server_signature,
    })
}

/// Verifies the RFC 5802 / RFC 7677 `server-final-message` (`v=<base64>`) in constant time.
#[must_use]
pub fn scram_verify_server_final(server_final: &str, expected_sig: &[u8; 32]) -> bool {
    let Some(sig_b64) = server_final.strip_prefix("v=") else {
        return false;
    };
    let Some(sig_bytes) = base64_decode(sig_b64) else {
        return false;
    };
    if sig_bytes.len() != expected_sig.len() {
        return false;
    }
    let mut diff = 0u8;
    for (a, b) in sig_bytes.iter().zip(expected_sig.iter()) {
        diff |= a ^ b;
    }
    diff == 0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rfc4648_base64_vectors() {
        let vectors = [
            ("", ""),
            ("f", "Zg=="),
            ("fo", "Zm8="),
            ("foo", "Zm9v"),
            ("foob", "Zm9vYg=="),
            ("fooba", "Zm9vYmE="),
            ("foobar", "Zm9vYmFy"),
        ];
        for (plain, expected) in vectors {
            assert_eq!(base64_encode(plain.as_bytes()), expected);
            assert_eq!(base64_decode(expected), Some(plain.as_bytes().to_vec()));
        }
    }

    #[test]
    fn credentials_debug_redacts_password() {
        let creds = SaslCredentials {
            username: "alice".to_string(),
            password: "super-secret-password".to_string(),
        };
        let debug = format!("{creds:?}");
        assert!(debug.contains("alice"));
        assert!(debug.contains("[REDACTED]"));
        assert!(!debug.contains("super-secret-password"));
    }

    #[test]
    fn sasl_plain_chunking_exact_400_and_over_400() {
        let exact = "A".repeat(400);
        let exact_chunks = chunk_sasl_payload(&exact);
        assert_eq!(exact_chunks.len(), 2);
        assert_eq!(exact_chunks[0].len(), 400);
        assert_eq!(exact_chunks[1], "+");

        let over = "B".repeat(405);
        let over_chunks = chunk_sasl_payload(&over);
        assert_eq!(over_chunks.len(), 2);
        assert_eq!(over_chunks[0].len(), 400);
        assert_eq!(over_chunks[1].len(), 5);
    }

    #[test]
    fn sasl_external_and_numeric_handling() {
        let client = SaslClient::new(SaslMechanism::External, None, true);
        assert_eq!(client.start(), "AUTHENTICATE EXTERNAL");
        assert_eq!(
            client.handle_challenge("+"),
            SaslAction::Send(vec!["AUTHENTICATE +".to_string()])
        );
        assert_eq!(
            client.handle_numeric(903, &["nick"]),
            Some(SaslAction::Succeeded)
        );
        assert_eq!(
            client.handle_numeric(904, &["nick"]),
            Some(SaslAction::FailedDisconnect { code: 904 })
        );
        assert_eq!(
            client.handle_numeric(908, &["nick", "PLAIN,EXTERNAL"]),
            Some(SaslAction::AvailableMechanisms(vec![
                "PLAIN".to_string(),
                "EXTERNAL".to_string()
            ]))
        );
    }

    #[test]
    fn scram_sha256_rfc7677_vectors() {
        assert_eq!(SaslMechanism::ScramSha256.as_str(), "SCRAM-SHA-256");
        assert_eq!(
            SaslMechanism::parse("scram-sha-256"),
            Some(SaslMechanism::ScramSha256)
        );
        assert_eq!(scram_escape_username("a=b,c"), "a=3Db=2Cc");

        // Official RFC 7677 Section 3 test vector.
        let client_nonce = "rOprNGfwEbeRWgbNEkqO";
        let client_first = scram_client_first_message("user", client_nonce);
        assert_eq!(client_first, "n,,n=user,r=rOprNGfwEbeRWgbNEkqO");
        let client_first_bare = "n=user,r=rOprNGfwEbeRWgbNEkqO";
        let server_first = "r=rOprNGfwEbeRWgbNEkqO%hvYDpWUa2RaTCAfuxFIlj)hNlF$k0,s=W22ZaJ0SNY7soEsUEjb6gQ==,i=4096";

        let final_msg =
            scram_sha256_client_final(client_first_bare, server_first, client_nonce, "pencil")
                .expect("RFC 7677 client-final");
        assert_eq!(
            final_msg.message,
            "c=biws,r=rOprNGfwEbeRWgbNEkqO%hvYDpWUa2RaTCAfuxFIlj)hNlF$k0,p=dHzbZapWIk4jUhN+Ute9ytag9zjfMHgsqmmiz7AndVQ="
        );
        assert!(scram_verify_server_final(
            "v=6rriTRBi23WpRR/wtup+mMhUZUn/dB5nLTJRsjl95G4=",
            &final_msg.expected_server_signature
        ));
        assert!(!scram_verify_server_final(
            "v=AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=",
            &final_msg.expected_server_signature
        ));

        // Missing credentials still fail safely.
        let required = SaslClient::new(SaslMechanism::ScramSha256, None, true);
        assert_eq!(required.start(), "AUTHENTICATE SCRAM-SHA-256");
        assert_eq!(
            required.handle_challenge("+"),
            SaslAction::FailedDisconnect { code: 904 }
        );
        let optional = SaslClient::new(SaslMechanism::ScramSha256, None, false);
        assert_eq!(optional.handle_challenge("+"), SaslAction::FailedContinue);
    }
}
