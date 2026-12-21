//! Security boundary helpers for external URL validation, argv-only launching,
//! CSP verification, and WebView navigation filtering.

use std::fmt;
use std::process::{Command, Stdio};

use irc_format::sanitize_external_url;

use crate::assets::{AssetError, normalize_asset_path};
use crate::{CSP_HEADER, INTERNAL_APP_ORIGIN};

/// Required directives that must be present in any active CSP header.
const REQUIRED_CSP_DIRECTIVES: &[&str] = &[
    "default-src 'none'",
    "connect-src 'none'",
    "object-src 'none'",
    "base-uri 'none'",
    "form-action 'none'",
];

/// Security policy violation or launcher failure.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SecurityError {
    /// External URL failed strict `http://`/`https://` sanitization.
    InvalidExternalUrl,
    /// Active CSP header is missing one or more mandatory directives.
    WeakCspHeader(&'static str),
    /// WebView navigation attempted to leave `zirc://app/`.
    NavigationBlocked,
    /// OS URL opener exited with a failure or could not be spawned.
    LaunchFailed(String),
}

impl fmt::Display for SecurityError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidExternalUrl => f.write_str("blocked unsafe or invalid external URL"),
            Self::WeakCspHeader(directive) => {
                write!(f, "CSP header missing required directive: {directive}")
            }
            Self::NavigationBlocked => {
                f.write_str("blocked WebView navigation outside zirc://app/")
            }
            Self::LaunchFailed(msg) => write!(f, "failed to launch external URL handler: {msg}"),
        }
    }
}

impl std::error::Error for SecurityError {}

/// Validates an external URL for safe handoff to the OS browser.
///
/// Delegates directly to [`irc_format::sanitize_external_url`], which only
/// permits `http://` and `https://` URLs without control or bidi characters.
pub fn validate_external_url(url: &str) -> Result<&str, SecurityError> {
    sanitize_external_url(url).ok_or(SecurityError::InvalidExternalUrl)
}

/// Checks whether a WebView navigation target stays strictly within `zirc://app/`.
#[must_use]
pub fn is_internal_navigation_allowed(url: &str) -> bool {
    if !url.starts_with(INTERNAL_APP_ORIGIN) {
        return false;
    }
    if url == INTERNAL_APP_ORIGIN {
        return true;
    }
    matches!(normalize_asset_path(url), Ok(_) | Err(AssetError::NotFound))
}

/// Verifies that a CSP header enforces all required zero-trust directives.
pub fn verify_csp_header(header: &str) -> Result<(), SecurityError> {
    for directive in REQUIRED_CSP_DIRECTIVES {
        if !header.contains(directive) {
            return Err(SecurityError::WeakCspHeader(directive));
        }
    }
    Ok(())
}

/// Verifies the crate's built-in [`CSP_HEADER`].
pub fn verify_default_csp() -> Result<(), SecurityError> {
    verify_csp_header(CSP_HEADER)
}

/// Builds an argv-only command specification for opening a validated external URL.
///
/// Never invokes a shell interpreter.
pub fn build_open_url_command(url: &str) -> Result<(&'static str, Vec<String>), SecurityError> {
    let validated = validate_external_url(url)?;
    Ok(("gio", vec!["open".to_owned(), validated.to_owned()]))
}

/// Opens a validated external URL using `gio open` (or `xdg-open` fallback) via argv only.
pub fn open_external_url(url: &str) -> Result<(), SecurityError> {
    let validated = validate_external_url(url)?;

    let gio_status = Command::new("gio")
        .args(["open", validated])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn();

    if gio_status.is_ok() {
        return Ok(());
    }

    Command::new("xdg-open")
        .arg(validated)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map(|_| ())
        .map_err(|err| SecurityError::LaunchFailed(err.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_safe_http_and_https_urls() {
        assert_eq!(
            validate_external_url("https://example.org/docs"),
            Ok("https://example.org/docs")
        );
        assert_eq!(
            validate_external_url("http://example.org/page"),
            Ok("http://example.org/page")
        );
    }

    #[test]
    fn blocks_dangerous_url_schemes_and_control_chars() {
        for bad in [
            "javascript:alert(1)",
            "file:///etc/passwd",
            "data:text/html,<script>alert(1)</script>",
            "vbscript:msgbox(1)",
            "https://example.org/\u{202E}evil",
            "https://example.org/\x07bell",
            "",
        ] {
            assert_eq!(
                validate_external_url(bad),
                Err(SecurityError::InvalidExternalUrl),
                "expected rejection for {bad:?}"
            );
        }
    }

    #[test]
    fn restricts_webview_navigation_to_internal_origin() {
        assert!(is_internal_navigation_allowed("zirc://app/"));
        assert!(is_internal_navigation_allowed("zirc://app/js/chat.js"));
        assert!(is_internal_navigation_allowed(
            "zirc://app/styles/tokens.css"
        ));
        assert!(!is_internal_navigation_allowed("https://example.org/"));
        assert!(!is_internal_navigation_allowed("file:///etc/passwd"));
        assert!(!is_internal_navigation_allowed("zirc://app/../Cargo.toml"));
        assert!(!is_internal_navigation_allowed("javascript:alert(1)"));
    }

    #[test]
    fn verifies_default_csp_and_rejects_weak_headers() {
        assert_eq!(verify_default_csp(), Ok(()));
        assert_eq!(
            verify_csp_header("default-src 'self'"),
            Err(SecurityError::WeakCspHeader("default-src 'none'"))
        );
    }

    #[test]
    fn default_csp_allows_custom_scheme_assets_via_scheme_source() {
        for directive in [
            "style-src 'self' zirc:",
            "script-src 'self' zirc:",
            "img-src 'self' zirc: data:",
            "font-src 'self' zirc:",
        ] {
            assert!(
                CSP_HEADER.contains(directive),
                "CSP_HEADER missing zirc: scheme-source directive: {directive}"
            );
        }
        assert!(!CSP_HEADER.contains("'unsafe-inline'"));
        assert!(!CSP_HEADER.contains("'unsafe-eval'"));
        assert_eq!(verify_default_csp(), Ok(()));
    }

    #[test]
    fn builds_argv_only_opener_command() {
        assert_eq!(
            build_open_url_command("https://example.org"),
            Ok((
                "gio",
                vec!["open".to_owned(), "https://example.org".to_owned()]
            ))
        );
        assert_eq!(
            build_open_url_command("javascript:alert(1)"),
            Err(SecurityError::InvalidExternalUrl)
        );
    }
}
