#![forbid(unsafe_code)]

use std::fs;
use std::path::Path;

use irc_ui::CSP_HEADER;
use irc_ui::json_codec::{MAX_JSON_BYTES, MAX_JSON_DEPTH, validate_json_frame};
use irc_ui::security::verify_default_csp;

fn collect_files(dir: &Path, out: &mut Vec<std::path::PathBuf>) {
    if let Ok(entries) = fs::read_dir(dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                collect_files(&path, out);
            } else {
                out.push(path);
            }
        }
    }
}

#[test]
fn default_csp_is_strict() {
    verify_default_csp().expect("default CSP must pass strict directive checks");
    for directive in [
        "style-src 'self' zirc:",
        "script-src 'self' zirc:",
        "img-src 'self' zirc: data:",
        "font-src 'self' zirc:",
    ] {
        assert!(
            CSP_HEADER.contains(directive),
            "CSP_HEADER must allow the zirc: scheme source, missing: {directive}"
        );
    }
    assert!(!CSP_HEADER.contains("'unsafe-inline'"));
    assert!(!CSP_HEADER.contains("'unsafe-eval'"));
}

#[test]
fn assets_contain_no_dangerous_dom_sinks_or_external_urls() {
    let assets_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("assets");
    let mut files = Vec::new();
    collect_files(&assets_dir, &mut files);
    assert!(
        !files.is_empty(),
        "expected assets in crates/irc-ui/assets/"
    );

    let forbidden = [
        "innerHTML",
        "outerHTML",
        "document.write",
        "eval(",
        "Function(",
        "http://",
        "https://",
        "onclick=",
        "onerror=",
        "onload=",
        "fetch(",
        "XMLHttpRequest",
        "localStorage",
        "sessionStorage",
        "indexedDB",
    ];

    for file in files {
        let ext = file.extension().and_then(|e| e.to_str()).unwrap_or("");
        if !matches!(ext, "html" | "js" | "css") {
            continue;
        }
        let content = fs::read_to_string(&file).expect("read asset file");
        for (line_idx, line) in content.lines().enumerate() {
            for needle in forbidden {
                if !line.contains(needle) {
                    continue;
                }
                if matches!(needle, "http://" | "https://") && line.contains("startsWith(") {
                    continue;
                }
                panic!(
                    "forbidden pattern {needle:?} found in {}:{}: {}",
                    file.display(),
                    line_idx + 1,
                    line.trim()
                );
            }
        }
    }
}

#[test]
fn asset_scanner_covers_rebuilt_assets() {
    let assets_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("assets");
    let mut files = Vec::new();
    collect_files(&assets_dir, &mut files);
    let relative: Vec<String> = files
        .iter()
        .map(|path| {
            path.strip_prefix(&assets_dir)
                .unwrap_or(path)
                .to_string_lossy()
                .replace('\\', "/")
        })
        .collect();

    for expected in [
        "index.html",
        "js/app.js",
        "js/chat.js",
        "js/composer.js",
        "js/icons.js",
        "js/layout.js",
        "js/onboarding.js",
        "js/shortcuts.js",
        "styles/tokens.css",
        "styles/layout.css",
        "styles/components.css",
        "styles/a11y.css",
    ] {
        assert!(
            relative.iter().any(|rel| rel == expected),
            "security scanner must cover asset {expected}; discovered {relative:?}"
        );
    }
}

#[test]
fn json_codec_rejects_oversized_and_deeply_nested_frames() {
    let oversized = " ".repeat(MAX_JSON_BYTES + 1);
    assert!(validate_json_frame(&oversized).is_err());

    let deep = format!(
        "{}{}",
        "[".repeat(MAX_JSON_DEPTH + 1),
        "]".repeat(MAX_JSON_DEPTH + 1)
    );
    assert!(validate_json_frame(&deep).is_err());

    assert!(validate_json_frame("{\"cmd\":\"ping\"}").is_ok());
}
