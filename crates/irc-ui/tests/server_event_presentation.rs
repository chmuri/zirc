//! Offline contract checks for human-readable server quit events.

#![forbid(unsafe_code)]

use std::fs;
use std::path::PathBuf;

fn asset_path(relative: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("assets")
        .join(relative)
}

fn read_asset(relative: &str) -> String {
    let path = asset_path(relative);
    fs::read_to_string(&path)
        .unwrap_or_else(|error| panic!("failed to read {}: {error}", path.display()))
}

#[test]
fn quit_events_have_a_human_summary_and_native_details_disclosure() {
    let chat = read_asset("js/chat.js");

    for marker in [
        "function createQuitEventContent",
        "function parsePingTimeoutSeconds",
        "document.createElement(\"details\")",
        "document.createElement(\"summary\")",
        "chat.system.quit",
        "chat.system.details",
        "chat.system.server_reason",
    ] {
        assert!(chat.contains(marker), "chat.js is missing {marker:?}");
    }
    assert!(
        chat.contains("reasonNode.textContent = reason"),
        "server-provided reason must be rendered as text"
    );
    assert!(
        chat.contains(r#"reasonNode.setAttribute("dir", "auto")"#),
        "server-provided reason must support mixed-direction text"
    );
    assert!(
        !chat.contains("innerHTML"),
        "chat.js must not render untrusted server details as HTML"
    );
}

#[test]
fn timeout_copy_is_limited_to_the_known_ping_timeout_format() {
    let chat = read_asset("js/chat.js");

    assert!(
        chat.contains("/^ping timeout:\\s*(\\d+)\\s*seconds?$/i"),
        "timeout recognition must match the known Ping timeout duration format"
    );
    assert!(
        chat.contains("chat.system.ping_timeout"),
        "known timeouts must use a localized human explanation"
    );
    assert!(
        chat.contains("zirc-message-quit") && chat.contains("is-timeout"),
        "quit and timeout states must be represented explicitly"
    );
}

#[test]
fn quit_event_copy_is_available_in_both_locales() {
    let pl = read_asset("i18n/pl.js");
    let en = read_asset("i18n/en.js");

    for key in [
        "chat.system.quit",
        "chat.system.ping_timeout",
        "chat.system.server_reason",
        "chat.system.details",
    ] {
        assert!(pl.contains(&format!("\"{key}\"")), "PL is missing {key}");
        assert!(en.contains(&format!("\"{key}\"")), "EN is missing {key}");
    }
}

#[test]
fn quit_event_styles_use_design_tokens_and_support_reduced_motion() {
    let css = read_asset("styles/components.css");

    for marker in [
        ".zirc-message-quit",
        ".zirc-system-event-content",
        ".zirc-system-event-details summary",
        "var(--zirc-status-warn)",
        "@media (prefers-reduced-motion: reduce)",
    ] {
        assert!(css.contains(marker), "components.css is missing {marker:?}");
    }
}
