//! Zero-dependency persistence layer: XDG/OS paths, custom config parser/writer,
//! atomic file replacement, and background log rotation.

#![forbid(unsafe_code)]

pub mod atomic;
pub mod config;
pub mod logger;
pub mod paths;

use std::fmt;
use std::path::PathBuf;

pub use atomic::write_atomic;
pub use config::{
    ConfigWarning, ParsedConfig, load_config, parse_config, save_config, serialize_config,
};
pub use logger::{
    DEFAULT_MAX_LOG_BYTES, LogWriter, UtcDate, civil_from_days, format_rfc3339_utc,
    format_utc_date, sanitize_path_component,
};

/// Wrapper for sensitive values (SASL passwords, channel keys) that never leaks in `Debug`.
#[derive(Clone, PartialEq, Eq)]
pub struct SecretString(String);

impl SecretString {
    /// Creates a new secret wrapper.
    #[must_use]
    pub fn new(secret: impl Into<String>) -> Self {
        Self(secret.into())
    }

    /// Exposes the underlying secret strictly at the point of authentication.
    #[must_use]
    pub fn expose(&self) -> &str {
        &self.0
    }

    /// Returns true if the stored secret is empty.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

impl fmt::Debug for SecretString {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("[REDACTED]")
    }
}

/// Platform-resolved application directories (XDG on Linux, AppData on Windows, Library on macOS).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StorePaths {
    /// Configuration directory (e.g. `~/.config/zirc`).
    pub config_dir: PathBuf,
    /// Persistent data and logs directory (e.g. `~/.local/share/zirc`).
    pub data_dir: PathBuf,
    /// Cache directory (e.g. `~/.cache/zirc`).
    pub cache_dir: PathBuf,
    /// State directory (e.g. `~/.local/state/zirc`).
    pub state_dir: PathBuf,
}

/// Configuration for a single IRC network profile.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServerConfig {
    /// Stable profile identifier.
    pub id: String,
    /// Human-friendly display name (e.g. "Libera.Chat").
    pub name: String,
    /// Server hostname.
    pub host: String,
    /// TCP port (default: 6697 for TLS).
    pub port: u16,
    /// Enables TLS with OS certificate verification (default: true).
    pub tls: bool,
    /// Preferred nickname.
    pub nick: String,
    /// Optional SASL account username.
    pub sasl_username: Option<String>,
    /// Optional SASL password (redacted in Debug).
    pub sasl_password: Option<SecretString>,
    /// Channels to auto-join after registration.
    pub auto_join: Vec<String>,
}

/// Top-level `zirc` application configuration.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct AppConfig {
    /// Selected visual theme identifier.
    pub theme: String,
    /// Configured IRC networks.
    pub servers: Vec<ServerConfig>,
}

/// Single chat log record queued for the dedicated background writer thread.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LogRecord {
    /// Network profile identifier.
    pub network: String,
    /// Target channel or peer nickname.
    pub target: String,
    /// UTC Unix timestamp in seconds.
    pub timestamp_secs: u64,
    /// Formatted plain-text log line.
    pub line: String,
}

/// Persistence and configuration errors.
#[derive(Debug)]
pub enum StoreError {
    /// Underlying filesystem error.
    Io(std::io::Error),
    /// Invalid configuration syntax on a specific line.
    Parse {
        /// 1-based line number.
        line: usize,
        /// Human-readable error detail.
        message: String,
    },
    /// Rejected unsafe path component (path traversal attempt).
    UnsafePathComponent(String),
}

impl fmt::Display for StoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(err) => write!(f, "storage I/O error: {err}"),
            Self::Parse { line, message } => {
                write!(f, "configuration parse error at line {line}: {message}")
            }
            Self::UnsafePathComponent(name) => {
                write!(f, "rejected unsafe storage path component: {name}")
            }
        }
    }
}

impl std::error::Error for StoreError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(err) => Some(err),
            Self::Parse { .. } | Self::UnsafePathComponent(_) => None,
        }
    }
}

impl From<std::io::Error> for StoreError {
    fn from(value: std::io::Error) -> Self {
        Self::Io(value)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn secret_string_is_redacted_in_debug() {
        let secret = SecretString::new("super-secret-sasl-password");
        let debug_output = format!("{secret:?}");
        assert_eq!(debug_output, "[REDACTED]");
        assert!(!debug_output.contains("super-secret"));
        assert_eq!(secret.expose(), "super-secret-sasl-password");
    }
}
