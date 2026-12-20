#![forbid(unsafe_code)]

use std::fs;
use std::path::Path;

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
    ];

    for file in files {
        let ext = file.extension().and_then(|e| e.to_str()).unwrap_or("");
        if !matches!(ext, "html" | "js" | "css") {
            continue;
        }
        let content = fs::read_to_string(&file).expect("read asset file");
        for needle in forbidden {
            if matches!(needle, "http://" | "https://") {
                for line in content.lines() {
                    if line.contains(needle) && !line.contains("startsWith(") {
                        panic!(
                            "external URL pattern {needle:?} found in {}: {line}",
                            file.display()
                        );
                    }
                }
            } else {
                assert!(
                    !content.contains(needle),
                    "forbidden pattern {needle:?} found in {}",
                    file.display()
                );
            }
        }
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
