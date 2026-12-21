//! Bounded, pure-`std` SOCKS5 (RFC 1928 / RFC 1929) and HTTP `CONNECT` proxy
//! handshake helpers.
//!
//! No external crates are used. Proxy passwords are redacted in `Debug` output
//! and never included in error messages or logs.

use std::fmt;
use std::io::{self, Read, Write};
use std::net::{IpAddr, TcpStream};
use std::time::Duration;

use crate::ClientError;
use crate::transport::resolve_addrs;

/// Maximum bytes accepted from an HTTP `CONNECT` proxy response header.
const MAX_HTTP_RESPONSE_BYTES: usize = 8192;

/// Maximum hostname or credential length allowed by RFC 1928 / RFC 1929.
const MAX_SOCKS5_FIELD_LEN: usize = 255;

/// Supported proxy protocols.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProxyKind {
    /// SOCKS5 proxy (RFC 1928, optional RFC 1929 username/password auth).
    Socks5,
    /// HTTP `CONNECT` tunneling proxy (optional Basic auth).
    Http,
}

impl ProxyKind {
    /// Parses a proxy protocol name case-insensitively (`"socks5"`, `"http"`).
    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "socks5" | "socks5h" => Some(Self::Socks5),
            "http" | "https" => Some(Self::Http),
            _ => None,
        }
    }

    /// Returns the canonical lowercase identifier for this proxy kind.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Socks5 => "socks5",
            Self::Http => "http",
        }
    }
}

/// Configuration for tunneling a TCP connection through a proxy.
#[derive(Clone, PartialEq, Eq)]
pub struct ProxyConfig {
    /// Proxy protocol (`socks5` or `http`).
    pub kind: ProxyKind,
    /// Proxy hostname or IP literal.
    pub host: String,
    /// Proxy TCP port (`1..=65535`).
    pub port: u16,
    /// Optional proxy authentication username.
    pub username: Option<String>,
    /// Optional proxy authentication password (redacted in `Debug`).
    pub password: Option<String>,
}

impl fmt::Debug for ProxyConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ProxyConfig")
            .field("kind", &self.kind)
            .field("host", &self.host)
            .field("port", &self.port)
            .field("has_username", &self.username.is_some())
            .field("password", &"[REDACTED]")
            .finish()
    }
}

impl ProxyConfig {
    /// Returns `(username, password)` when a non-empty username is configured.
    fn auth(&self) -> Option<(&str, &str)> {
        let user = self.username.as_deref()?;
        if user.is_empty() {
            return None;
        }
        let pass = self.password.as_deref().unwrap_or("");
        Some((user, pass))
    }
}

/// Connects to `proxy` and tunnels to `target_host:target_port`.
pub fn connect_via_proxy(
    proxy: &ProxyConfig,
    target_host: &str,
    target_port: u16,
    connect_timeout: Duration,
    read_timeout: Option<Duration>,
    write_timeout: Option<Duration>,
) -> Result<TcpStream, ClientError> {
    if proxy.host.trim().is_empty() || proxy.port == 0 {
        return Err(proxy_err(
            io::ErrorKind::InvalidInput,
            "invalid proxy host or port",
        ));
    }

    let addrs = resolve_addrs(&proxy.host, proxy.port)?;
    let mut last_err: Option<io::Error> = None;
    let mut connected: Option<TcpStream> = None;
    for addr in addrs {
        match TcpStream::connect_timeout(&addr, connect_timeout) {
            Ok(stream) => {
                connected = Some(stream);
                break;
            }
            Err(err) => last_err = Some(err),
        }
    }

    let mut stream = connected.ok_or_else(|| {
        ClientError::Io(last_err.unwrap_or_else(|| {
            io::Error::new(io::ErrorKind::NotConnected, "failed to connect to proxy")
        }))
    })?;

    let _ = stream.set_nodelay(true);
    if let Some(timeout) = read_timeout {
        stream.set_read_timeout(Some(timeout))?;
    }
    if let Some(timeout) = write_timeout {
        stream.set_write_timeout(Some(timeout))?;
    }

    match proxy.kind {
        ProxyKind::Socks5 => {
            socks5_handshake(&mut stream, target_host, target_port, proxy.auth())?;
        }
        ProxyKind::Http => {
            http_connect_handshake(&mut stream, target_host, target_port, proxy.auth())?;
        }
    }

    Ok(stream)
}

/// Performs a SOCKS5 `CONNECT` handshake (RFC 1928) with optional RFC 1929
/// username/password authentication.
pub fn socks5_handshake(
    stream: &mut TcpStream,
    target_host: &str,
    target_port: u16,
    auth: Option<(&str, &str)>,
) -> Result<(), ClientError> {
    if target_host.is_empty() || target_host.len() > MAX_SOCKS5_FIELD_LEN {
        return Err(proxy_err(
            io::ErrorKind::InvalidInput,
            "SOCKS5 target host length must be between 1 and 255 bytes",
        ));
    }
    if target_port == 0 {
        return Err(proxy_err(
            io::ErrorKind::InvalidInput,
            "SOCKS5 target port must be non-zero",
        ));
    }

    // Greeting: offer NO AUTH (0x00), and USERNAME/PASSWORD (0x02) if configured.
    if auth.is_some() {
        stream.write_all(&[0x05, 0x02, 0x00, 0x02])?;
    } else {
        stream.write_all(&[0x05, 0x01, 0x00])?;
    }
    stream.flush()?;

    let mut greeting_reply = [0u8; 2];
    stream.read_exact(&mut greeting_reply)?;
    if greeting_reply[0] != 0x05 {
        return Err(proxy_err(
            io::ErrorKind::InvalidData,
            "SOCKS5 proxy returned unsupported protocol version",
        ));
    }
    match greeting_reply[1] {
        0x00 => {}
        0x02 => {
            let Some((user, pass)) = auth else {
                return Err(proxy_err(
                    io::ErrorKind::PermissionDenied,
                    "SOCKS5 proxy requested authentication but none is configured",
                ));
            };
            socks5_password_auth(stream, user, pass)?;
        }
        0xFF => {
            return Err(proxy_err(
                io::ErrorKind::PermissionDenied,
                "SOCKS5 proxy rejected authentication methods",
            ));
        }
        _ => {
            return Err(proxy_err(
                io::ErrorKind::InvalidData,
                "SOCKS5 proxy selected unsupported authentication method",
            ));
        }
    }

    // CONNECT request (0x05, 0x01, 0x00, ATYP, DST.ADDR, DST.PORT).
    let mut req = Vec::with_capacity(4 + 1 + target_host.len() + 2);
    req.extend_from_slice(&[0x05, 0x01, 0x00]);
    match target_host.parse::<IpAddr>() {
        Ok(IpAddr::V4(v4)) => {
            req.push(0x01);
            req.extend_from_slice(&v4.octets());
        }
        Ok(IpAddr::V6(v6)) => {
            req.push(0x04);
            req.extend_from_slice(&v6.octets());
        }
        Err(_) => {
            req.push(0x03);
            req.push(target_host.len() as u8);
            req.extend_from_slice(target_host.as_bytes());
        }
    }
    req.extend_from_slice(&target_port.to_be_bytes());
    stream.write_all(&req)?;
    stream.flush()?;

    let mut reply_hdr = [0u8; 4];
    stream.read_exact(&mut reply_hdr)?;
    if reply_hdr[0] != 0x05 {
        return Err(proxy_err(
            io::ErrorKind::InvalidData,
            "SOCKS5 proxy returned invalid CONNECT response version",
        ));
    }
    if reply_hdr[1] != 0x00 {
        let code = reply_hdr[1];
        return Err(proxy_err(
            io::ErrorKind::ConnectionRefused,
            format!("SOCKS5 CONNECT failed with reply code 0x{code:02x}"),
        ));
    }

    // Drain BND.ADDR + BND.PORT so the tunnel starts cleanly on byte 0.
    match reply_hdr[3] {
        0x01 => {
            let mut rest = [0u8; 6];
            stream.read_exact(&mut rest)?;
        }
        0x04 => {
            let mut rest = [0u8; 18];
            stream.read_exact(&mut rest)?;
        }
        0x03 => {
            let mut len = [0u8; 1];
            stream.read_exact(&mut len)?;
            let mut rest = vec![0u8; len[0] as usize + 2];
            stream.read_exact(&mut rest)?;
        }
        _ => {
            return Err(proxy_err(
                io::ErrorKind::InvalidData,
                "SOCKS5 proxy returned invalid address type",
            ));
        }
    }

    Ok(())
}

fn socks5_password_auth(stream: &mut TcpStream, user: &str, pass: &str) -> Result<(), ClientError> {
    if user.len() > MAX_SOCKS5_FIELD_LEN || pass.len() > MAX_SOCKS5_FIELD_LEN {
        return Err(proxy_err(
            io::ErrorKind::InvalidInput,
            "SOCKS5 credentials must be at most 255 bytes each",
        ));
    }
    let mut req = Vec::with_capacity(3 + user.len() + pass.len());
    req.push(0x01);
    req.push(user.len() as u8);
    req.extend_from_slice(user.as_bytes());
    req.push(pass.len() as u8);
    req.extend_from_slice(pass.as_bytes());
    stream.write_all(&req)?;
    stream.flush()?;

    let mut reply = [0u8; 2];
    stream.read_exact(&mut reply)?;
    if reply[0] != 0x01 || reply[1] != 0x00 {
        return Err(proxy_err(
            io::ErrorKind::PermissionDenied,
            "SOCKS5 username/password authentication failed",
        ));
    }
    Ok(())
}

/// Performs an HTTP `CONNECT` tunnel handshake with optional Basic authentication.
pub fn http_connect_handshake(
    stream: &mut TcpStream,
    target_host: &str,
    target_port: u16,
    auth: Option<(&str, &str)>,
) -> Result<(), ClientError> {
    if target_host.is_empty() || target_port == 0 || has_ctl_or_crlf(target_host) {
        return Err(proxy_err(
            io::ErrorKind::InvalidInput,
            "invalid HTTP CONNECT target",
        ));
    }
    let target = if target_host.contains(':') && !target_host.starts_with('[') {
        format!("[{target_host}]:{target_port}")
    } else {
        format!("{target_host}:{target_port}")
    };

    let mut req = format!("CONNECT {target} HTTP/1.1\r\nHost: {target}\r\n");
    if let Some((user, pass)) = auth {
        if has_ctl_or_crlf(user) || has_ctl_or_crlf(pass) {
            return Err(proxy_err(
                io::ErrorKind::InvalidInput,
                "invalid control characters in proxy credentials",
            ));
        }
        let creds = format!("{user}:{pass}");
        let encoded = encode_base64(creds.as_bytes());
        req.push_str("Proxy-Authorization: Basic ");
        req.push_str(&encoded);
        req.push_str("\r\n");
    }
    req.push_str("\r\n");

    stream.write_all(req.as_bytes())?;
    stream.flush()?;

    let response = read_http_header(stream)?;
    let status_line = response.split("\r\n").next().unwrap_or("");
    let mut parts = status_line.split_whitespace();
    let version = parts.next().unwrap_or("");
    let code = parts.next().unwrap_or("");
    if !(version.starts_with("HTTP/1.")) {
        return Err(proxy_err(
            io::ErrorKind::InvalidData,
            "HTTP proxy returned invalid status line",
        ));
    }
    if code != "200" {
        return Err(proxy_err(
            io::ErrorKind::ConnectionRefused,
            format!("HTTP CONNECT failed with status {code}"),
        ));
    }
    Ok(())
}

fn read_http_header(stream: &mut TcpStream) -> Result<String, ClientError> {
    let mut buf = Vec::with_capacity(256);
    let mut byte = [0u8; 1];
    loop {
        if buf.len() >= MAX_HTTP_RESPONSE_BYTES {
            return Err(proxy_err(
                io::ErrorKind::InvalidData,
                "HTTP proxy response header exceeded maximum size",
            ));
        }
        let n = stream.read(&mut byte)?;
        if n == 0 {
            return Err(proxy_err(
                io::ErrorKind::UnexpectedEof,
                "HTTP proxy closed connection before completing CONNECT",
            ));
        }
        buf.push(byte[0]);
        if buf.ends_with(b"\r\n\r\n") {
            break;
        }
    }
    String::from_utf8(buf).map_err(|_| {
        proxy_err(
            io::ErrorKind::InvalidData,
            "HTTP proxy response header is not valid UTF-8",
        )
    })
}

fn has_ctl_or_crlf(value: &str) -> bool {
    value.bytes().any(|b| b < 0x20 || b == 0x7F)
}

fn encode_base64(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = if chunk.len() > 1 { chunk[1] as u32 } else { 0 };
        let b2 = if chunk.len() > 2 { chunk[2] as u32 } else { 0 };
        let triple = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((triple >> 18) & 0x3F) as usize] as char);
        out.push(TABLE[((triple >> 12) & 0x3F) as usize] as char);
        if chunk.len() > 1 {
            out.push(TABLE[((triple >> 6) & 0x3F) as usize] as char);
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(TABLE[(triple & 0x3F) as usize] as char);
        } else {
            out.push('=');
        }
    }
    out
}

fn proxy_err(kind: io::ErrorKind, message: impl Into<String>) -> ClientError {
    ClientError::Io(io::Error::new(kind, message.into()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;
    use std::thread;

    #[test]
    fn debug_redacts_proxy_password() {
        let cfg = ProxyConfig {
            kind: ProxyKind::Socks5,
            host: "127.0.0.1".to_owned(),
            port: 1080,
            username: Some("alice".to_owned()),
            password: Some("super-secret-password".to_owned()),
        };
        let rendered = format!("{cfg:?}");
        assert!(!rendered.contains("super-secret-password"));
        assert!(rendered.contains("[REDACTED]"));
    }

    #[test]
    fn base64_encodes_basic_auth() {
        assert_eq!(encode_base64(b"alice:secret"), "YWxpY2U6c2VjcmV0");
        assert_eq!(encode_base64(b"a"), "YQ==");
        assert_eq!(encode_base64(b"ab"), "YWI=");
    }

    #[test]
    fn socks5_no_auth_handshake_succeeds() {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock proxy");
        let addr = listener.local_addr().expect("local addr");
        let server = thread::spawn(move || {
            let (mut sock, _) = listener.accept().expect("accept");
            let mut greeting = [0u8; 3];
            sock.read_exact(&mut greeting).expect("read greeting");
            assert_eq!(greeting, [0x05, 0x01, 0x00]);
            sock.write_all(&[0x05, 0x00]).expect("write method");

            let mut hdr = [0u8; 4];
            sock.read_exact(&mut hdr).expect("read connect hdr");
            assert_eq!(hdr, [0x05, 0x01, 0x00, 0x03]);
            let mut len = [0u8; 1];
            sock.read_exact(&mut len).expect("read domain len");
            let mut rest = vec![0u8; len[0] as usize + 2];
            sock.read_exact(&mut rest).expect("read domain and port");
            assert_eq!(&rest[..len[0] as usize], b"irc.example.test");
            assert_eq!(
                u16::from_be_bytes([rest[len[0] as usize], rest[len[0] as usize + 1]]),
                6697
            );

            sock.write_all(&[0x05, 0x00, 0x00, 0x01, 127, 0, 0, 1, 0x1A, 0x29])
                .expect("write connect ok");
        });

        let proxy = ProxyConfig {
            kind: ProxyKind::Socks5,
            host: "127.0.0.1".to_owned(),
            port: addr.port(),
            username: None,
            password: None,
        };
        let _stream = connect_via_proxy(
            &proxy,
            "irc.example.test",
            6697,
            Duration::from_secs(2),
            Some(Duration::from_secs(2)),
            Some(Duration::from_secs(2)),
        )
        .expect("socks5 connect should succeed");
        server.join().expect("server thread");
    }

    #[test]
    fn socks5_username_password_auth_succeeds() {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock proxy");
        let addr = listener.local_addr().expect("local addr");
        let server = thread::spawn(move || {
            let (mut sock, _) = listener.accept().expect("accept");
            let mut greeting = [0u8; 4];
            sock.read_exact(&mut greeting).expect("read greeting");
            assert_eq!(greeting, [0x05, 0x02, 0x00, 0x02]);
            sock.write_all(&[0x05, 0x02]).expect("select user/pass");

            let mut auth_hdr = [0u8; 2];
            sock.read_exact(&mut auth_hdr).expect("read auth hdr");
            assert_eq!(auth_hdr[0], 0x01);
            let mut user = vec![0u8; auth_hdr[1] as usize];
            sock.read_exact(&mut user).expect("read user");
            assert_eq!(user, b"bob");
            let mut plen = [0u8; 1];
            sock.read_exact(&mut plen).expect("read pass len");
            let mut pass = vec![0u8; plen[0] as usize];
            sock.read_exact(&mut pass).expect("read pass");
            assert_eq!(pass, b"hunter2");
            sock.write_all(&[0x01, 0x00]).expect("auth ok");

            let mut hdr = [0u8; 4];
            sock.read_exact(&mut hdr).expect("read connect hdr");
            assert_eq!(hdr[3], 0x01);
            let mut rest = [0u8; 6];
            sock.read_exact(&mut rest).expect("read ipv4 + port");
            sock.write_all(&[0x05, 0x00, 0x00, 0x01, 127, 0, 0, 1, 0, 0])
                .expect("write connect ok");
        });

        let proxy = ProxyConfig {
            kind: ProxyKind::Socks5,
            host: "127.0.0.1".to_owned(),
            port: addr.port(),
            username: Some("bob".to_owned()),
            password: Some("hunter2".to_owned()),
        };
        let _stream = connect_via_proxy(
            &proxy,
            "127.0.0.1",
            6667,
            Duration::from_secs(2),
            Some(Duration::from_secs(2)),
            Some(Duration::from_secs(2)),
        )
        .expect("socks5 auth connect should succeed");
        server.join().expect("server thread");
    }

    #[test]
    fn http_connect_with_basic_auth_succeeds() {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock proxy");
        let addr = listener.local_addr().expect("local addr");
        let server = thread::spawn(move || {
            let (mut sock, _) = listener.accept().expect("accept");
            let req = read_http_header(&mut sock).expect("read http connect");
            assert!(req.starts_with("CONNECT irc.example.test:6697 HTTP/1.1\r\n"));
            assert!(req.contains("Proxy-Authorization: Basic YWxpY2U6c2VjcmV0\r\n"));
            sock.write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n")
                .expect("write 200");
        });

        let proxy = ProxyConfig {
            kind: ProxyKind::Http,
            host: "127.0.0.1".to_owned(),
            port: addr.port(),
            username: Some("alice".to_owned()),
            password: Some("secret".to_owned()),
        };
        let _stream = connect_via_proxy(
            &proxy,
            "irc.example.test",
            6697,
            Duration::from_secs(2),
            Some(Duration::from_secs(2)),
            Some(Duration::from_secs(2)),
        )
        .expect("http connect should succeed");
        server.join().expect("server thread");
    }

    #[test]
    fn http_connect_rejects_non_200_status() {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock proxy");
        let addr = listener.local_addr().expect("local addr");
        let server = thread::spawn(move || {
            let (mut sock, _) = listener.accept().expect("accept");
            let _ = read_http_header(&mut sock).expect("read http connect");
            sock.write_all(b"HTTP/1.1 407 Proxy Authentication Required\r\n\r\n")
                .expect("write 407");
        });

        let proxy = ProxyConfig {
            kind: ProxyKind::Http,
            host: "127.0.0.1".to_owned(),
            port: addr.port(),
            username: None,
            password: None,
        };
        let err = connect_via_proxy(
            &proxy,
            "irc.example.test",
            6697,
            Duration::from_secs(2),
            Some(Duration::from_secs(2)),
            Some(Duration::from_secs(2)),
        )
        .expect_err("407 must fail");
        assert!(format!("{err}").contains("407"));
        server.join().expect("server thread");
    }
}
