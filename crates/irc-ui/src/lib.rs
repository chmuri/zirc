//! Frontend shell, CLI parser, CSP security boundary, and native desktop window.
//!
//! The production desktop backend is Dioxus Desktop 0.7 (GTK3 + WebKit2GTK 4.1
//! on Linux, WebView2 on Windows, WKWebView on macOS) hosting the embedded
//! static frontend under the custom `zirc://app/` URI scheme. The headless
//! [`HeadlessHost`] remains available for CI and `--headless-smoke`.

#![forbid(unsafe_code)]

pub mod assets;
pub mod bridge;
pub mod config_adapter;
pub mod json_codec;

#[cfg(any(target_os = "linux", target_os = "windows", target_os = "macos"))]
pub mod platform;

pub mod security;

use std::fmt;

use irc_core::{Command, EventBatch};

/// Strict Content Security Policy enforced on the `zirc://app/` internal UI origin.
///
/// The explicit `zirc:` scheme-source is kept alongside `'self'`: on WebKit
/// (WebKitGTK / WKWebView) a custom-scheme document can have an opaque origin,
/// for which `'self'` matches nothing. The scheme still only resolves embedded,
/// allowlisted assets (`assets.rs`) because navigation is restricted to
/// `zirc://app/`.
pub const CSP_HEADER: &str = "default-src 'none'; style-src 'self' zirc:; script-src 'self' zirc:; \
    img-src 'self' zirc: data:; font-src 'self' zirc:; connect-src 'none'; frame-src 'none'; \
    object-src 'none'; base-uri 'none'; form-action 'none'";

/// Internal custom URI scheme origin used to serve embedded offline assets.
pub const INTERNAL_APP_ORIGIN: &str = "zirc://app/";

/// Frontend shell errors.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UiError {
    /// Unknown CLI option supplied by the user.
    UnknownCliArg(String),
    /// Native WebView backend is unavailable on this platform.
    NativeHostUnavailable,
    /// The native window or WebView stack failed to initialize.
    Platform(String),
}

impl fmt::Display for UiError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnknownCliArg(arg) => write!(f, "unknown command-line argument: {arg}"),
            Self::NativeHostUnavailable => {
                f.write_str("native WebView host is not available on this platform")
            }
            Self::Platform(message) => write!(f, "native window error: {message}"),
        }
    }
}

impl std::error::Error for UiError {}

/// Parsed CLI actions handled in pure `std` without `clap`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CliAction {
    /// Print application version and exit 0.
    ShowVersion,
    /// Print usage help and exit 0.
    ShowHelp,
    /// Execute non-interactive headless smoke verification and exit 0.
    HeadlessSmoke,
    /// Launch the interactive desktop UI.
    LaunchGui,
}

/// Parses command-line arguments (excluding `argv[0]`).
pub fn parse_cli_args<I, S>(args: I) -> Result<CliAction, UiError>
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    let mut action = CliAction::LaunchGui;
    for arg in args {
        match arg.as_ref() {
            "-V" | "--version" => return Ok(CliAction::ShowVersion),
            "-h" | "--help" => return Ok(CliAction::ShowHelp),
            "--headless-smoke" => action = CliAction::HeadlessSmoke,
            other => return Err(UiError::UnknownCliArg(other.to_owned())),
        }
    }
    Ok(action)
}

/// Platform abstraction boundary isolating Linux WebKitGTK 6.0, Windows WebView2,
/// and macOS WKWebView behind a single trait.
pub trait WebViewHost {
    /// Pushes a coalesced batch of engine events into the UI renderer.
    fn dispatch_events(&mut self, batch: &EventBatch) -> Result<(), UiError>;

    /// Drains any pending user commands emitted by the UI bridge.
    fn poll_commands(&mut self) -> Vec<Command>;
}

/// Minimal headless host used in CI and before Stage 5C wires the native WebView.
#[derive(Debug, Default)]
pub struct HeadlessHost {
    dispatched_batches: usize,
}

impl HeadlessHost {
    /// Returns the number of event batches observed by this headless host.
    #[must_use]
    pub const fn dispatched_batches(&self) -> usize {
        self.dispatched_batches
    }
}

impl WebViewHost for HeadlessHost {
    fn dispatch_events(&mut self, _batch: &EventBatch) -> Result<(), UiError> {
        self.dispatched_batches += 1;
        Ok(())
    }

    fn poll_commands(&mut self) -> Vec<Command> {
        Vec::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_standard_cli_flags() {
        assert_eq!(parse_cli_args(["--version"]), Ok(CliAction::ShowVersion));
        assert_eq!(parse_cli_args(["-h"]), Ok(CliAction::ShowHelp));
        assert_eq!(
            parse_cli_args(["--headless-smoke"]),
            Ok(CliAction::HeadlessSmoke)
        );
        assert_eq!(parse_cli_args(Vec::<&str>::new()), Ok(CliAction::LaunchGui));
        assert_eq!(
            parse_cli_args(["--invalid"]),
            Err(UiError::UnknownCliArg("--invalid".to_owned()))
        );
    }

    #[test]
    fn csp_blocks_network_and_default_sources() {
        assert!(CSP_HEADER.contains("default-src 'none'"));
        assert!(CSP_HEADER.contains("connect-src 'none'"));
    }
}
