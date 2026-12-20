//! Static accessibility (WCAG 2.2 AA) and RTL/Unicode checks for `irc-ui` assets.

use std::fs;
use std::path::PathBuf;

fn assets_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("assets")
}

fn read_asset(rel: &str) -> String {
    let path = assets_dir().join(rel);
    fs::read_to_string(&path)
        .unwrap_or_else(|err| panic!("failed to read {}: {err}", path.display()))
}

fn read_all_styles() -> String {
    let dir = assets_dir().join("styles");
    let mut combined = String::new();
    let mut entries: Vec<_> = fs::read_dir(&dir)
        .unwrap_or_else(|err| panic!("failed to read {}: {err}", dir.display()))
        .filter_map(Result::ok)
        .filter(|e| e.path().extension().and_then(|s| s.to_str()) == Some("css"))
        .collect();
    entries.sort_by_key(|e| e.path());
    for entry in entries {
        let content = fs::read_to_string(entry.path())
            .unwrap_or_else(|err| panic!("failed to read {}: {err}", entry.path().display()));
        combined.push_str(&content);
        combined.push('\n');
    }
    combined
}

#[test]
fn html_contains_required_landmarks_and_live_region() {
    let html = read_asset("index.html");

    assert!(html.contains("<nav"), "missing <nav> landmark");
    assert!(html.contains("<main"), "missing <main> landmark");
    assert!(html.contains("<aside"), "missing <aside> landmark");
    assert!(
        html.contains(r#"aria-live="polite""#),
        "missing aria-live=\"polite\" region"
    );
}

#[test]
fn css_contains_focus_visible_reduced_motion_color_scheme_and_bidi() {
    let css = read_all_styles();

    assert!(
        css.contains(":focus-visible"),
        "missing :focus-visible focus indicator rule"
    );
    assert!(
        css.contains("@media (prefers-reduced-motion: reduce)"),
        "missing @media (prefers-reduced-motion: reduce) rule"
    );
    assert!(
        css.contains("@media (prefers-color-scheme:"),
        "missing @media (prefers-color-scheme: ...) rule"
    );
    assert!(
        css.contains("unicode-bidi: isolate"),
        "missing unicode-bidi: isolate rule for Bidi safety"
    );
}

#[test]
fn html_contains_dir_auto_for_mixed_rtl_ltr_content() {
    let html = read_asset("index.html");
    assert!(
        html.contains(r#"dir="auto""#),
        "missing dir=\"auto\" attribute for mixed RTL/LTR text"
    );
}
