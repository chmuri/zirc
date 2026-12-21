//! Embedded offline assets served exclusively under the `zirc://app/` scheme.
//!
//! No local HTTP server or filesystem traversal is ever performed.

use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};

use crate::INTERNAL_APP_ORIGIN;

/// Maximum number of dynamic custom emoji assets held in memory.
pub const MAX_CUSTOM_EMOJI_ASSETS: usize = 16 * 256;

/// Maximum total size of all dynamic custom emoji assets held in memory (8 MiB).
pub const MAX_CUSTOM_EMOJI_BYTES: usize = 8 * 1024 * 1024;

/// A validated in-memory custom emoji asset served under `zirc://app/emoji/<id>`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DynamicEmojiAsset {
    /// Strict MIME type from the safe image allowlist.
    pub content_type: &'static str,
    /// Validated image bytes.
    pub bytes: Vec<u8>,
}

struct CustomEmojiRegistry {
    assets: HashMap<String, DynamicEmojiAsset>,
    total_bytes: usize,
}

fn custom_emoji_registry() -> &'static Mutex<CustomEmojiRegistry> {
    static REGISTRY: OnceLock<Mutex<CustomEmojiRegistry>> = OnceLock::new();
    REGISTRY.get_or_init(|| {
        Mutex::new(CustomEmojiRegistry {
            assets: HashMap::new(),
            total_bytes: 0,
        })
    })
}

/// Returns the canonical safe MIME type for a custom emoji file extension, if allowed.
#[must_use]
pub fn allowed_emoji_mime(file_name: &str) -> Option<&'static str> {
    let lower = file_name.to_ascii_lowercase();
    if lower.ends_with(".png") {
        Some("image/png")
    } else if lower.ends_with(".webp") {
        Some("image/webp")
    } else if lower.ends_with(".gif") {
        Some("image/gif")
    } else if lower.ends_with(".svg") {
        Some("image/svg+xml")
    } else {
        None
    }
}

/// Registers an opaque custom emoji asset in the bounded in-memory allowlist.
///
/// Rejects empty or unsafe IDs, disallowed MIME types, and payloads exceeding the
/// entry or total-byte caps.
pub fn register_custom_emoji_asset(id: String, content_type: &'static str, bytes: Vec<u8>) -> bool {
    if id.is_empty()
        || id.len() > 128
        || !id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    {
        return false;
    }
    if !matches!(
        content_type,
        "image/png" | "image/webp" | "image/gif" | "image/svg+xml"
    ) {
        return false;
    }
    if bytes.is_empty() || bytes.len() > MAX_CUSTOM_EMOJI_BYTES {
        return false;
    }
    let Ok(mut guard) = custom_emoji_registry().lock() else {
        return false;
    };
    let prev_len = guard.assets.get(&id).map_or(0, |asset| asset.bytes.len());
    let new_total = guard
        .total_bytes
        .saturating_sub(prev_len)
        .saturating_add(bytes.len());
    if (!guard.assets.contains_key(&id) && guard.assets.len() >= MAX_CUSTOM_EMOJI_ASSETS)
        || new_total > MAX_CUSTOM_EMOJI_BYTES
    {
        return false;
    }
    guard.total_bytes = new_total;
    guard.assets.insert(
        id,
        DynamicEmojiAsset {
            content_type,
            bytes,
        },
    );
    true
}

/// Resolves a dynamic custom emoji asset served under `zirc://app/emoji/<opaque-id>`.
pub fn get_custom_emoji_asset(input: &str) -> Result<DynamicEmojiAsset, AssetError> {
    let normalized = normalize_asset_path(input)?;
    let id = normalized
        .strip_prefix("emoji/")
        .ok_or(AssetError::NotFound)?;
    if id.is_empty()
        || id.contains('/')
        || !id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    {
        return Err(AssetError::PathTraversalRejected);
    }
    let guard = custom_emoji_registry()
        .lock()
        .map_err(|_| AssetError::NotFound)?;
    guard.assets.get(id).cloned().ok_or(AssetError::NotFound)
}

/// A single compiled-in asset entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EmbeddedAsset {
    /// Canonical relative path under `zirc://app/`.
    pub path: &'static str,
    /// Strict MIME type sent with the response.
    pub content_type: &'static str,
    /// Raw asset bytes embedded at compile time.
    pub bytes: &'static [u8],
}

/// Static allowlist of embedded UI assets.
const ASSET_TABLE: &[EmbeddedAsset] = &[
    EmbeddedAsset {
        path: "index.html",
        content_type: "text/html; charset=utf-8",
        bytes: include_bytes!("../assets/index.html"),
    },
    EmbeddedAsset {
        path: "styles/tokens.css",
        content_type: "text/css; charset=utf-8",
        bytes: include_bytes!("../assets/styles/tokens.css"),
    },
    EmbeddedAsset {
        path: "styles/layout.css",
        content_type: "text/css; charset=utf-8",
        bytes: include_bytes!("../assets/styles/layout.css"),
    },
    EmbeddedAsset {
        path: "styles/components.css",
        content_type: "text/css; charset=utf-8",
        bytes: include_bytes!("../assets/styles/components.css"),
    },
    EmbeddedAsset {
        path: "styles/emoji.css",
        content_type: "text/css; charset=utf-8",
        bytes: include_bytes!("../assets/styles/emoji.css"),
    },
    EmbeddedAsset {
        path: "styles/a11y.css",
        content_type: "text/css; charset=utf-8",
        bytes: include_bytes!("../assets/styles/a11y.css"),
    },
    EmbeddedAsset {
        path: "i18n/pl.js",
        content_type: "text/javascript; charset=utf-8",
        bytes: include_bytes!("../assets/i18n/pl.js"),
    },
    EmbeddedAsset {
        path: "i18n/en.js",
        content_type: "text/javascript; charset=utf-8",
        bytes: include_bytes!("../assets/i18n/en.js"),
    },
    EmbeddedAsset {
        path: "js/i18n.js",
        content_type: "text/javascript; charset=utf-8",
        bytes: include_bytes!("../assets/js/i18n.js"),
    },
    EmbeddedAsset {
        path: "js/chat.js",
        content_type: "text/javascript; charset=utf-8",
        bytes: include_bytes!("../assets/js/chat.js"),
    },
    EmbeddedAsset {
        path: "js/context-menu.js",
        content_type: "text/javascript; charset=utf-8",
        bytes: include_bytes!("../assets/js/context-menu.js"),
    },
    EmbeddedAsset {
        path: "js/emoji-catalog.js",
        content_type: "text/javascript; charset=utf-8",
        bytes: include_bytes!("../assets/js/emoji-catalog.js"),
    },
    EmbeddedAsset {
        path: "js/emoji.js",
        content_type: "text/javascript; charset=utf-8",
        bytes: include_bytes!("../assets/js/emoji.js"),
    },
    EmbeddedAsset {
        path: "js/composer.js",
        content_type: "text/javascript; charset=utf-8",
        bytes: include_bytes!("../assets/js/composer.js"),
    },
    EmbeddedAsset {
        path: "js/icons.js",
        content_type: "text/javascript; charset=utf-8",
        bytes: include_bytes!("../assets/js/icons.js"),
    },
    EmbeddedAsset {
        path: "js/layout.js",
        content_type: "text/javascript; charset=utf-8",
        bytes: include_bytes!("../assets/js/layout.js"),
    },
    EmbeddedAsset {
        path: "js/onboarding.js",
        content_type: "text/javascript; charset=utf-8",
        bytes: include_bytes!("../assets/js/onboarding.js"),
    },
    EmbeddedAsset {
        path: "js/network-modal.js",
        content_type: "text/javascript; charset=utf-8",
        bytes: include_bytes!("../assets/js/network-modal.js"),
    },
    EmbeddedAsset {
        path: "js/join-modal.js",
        content_type: "text/javascript; charset=utf-8",
        bytes: include_bytes!("../assets/js/join-modal.js"),
    },
    EmbeddedAsset {
        path: "js/shortcuts.js",
        content_type: "text/javascript; charset=utf-8",
        bytes: include_bytes!("../assets/js/shortcuts.js"),
    },
    EmbeddedAsset {
        path: "js/settings.js",
        content_type: "text/javascript; charset=utf-8",
        bytes: include_bytes!("../assets/js/settings.js"),
    },
    EmbeddedAsset {
        path: "js/raw-log.js",
        content_type: "text/javascript; charset=utf-8",
        bytes: include_bytes!("../assets/js/raw-log.js"),
    },
    EmbeddedAsset {
        path: "js/app.js",
        content_type: "text/javascript; charset=utf-8",
        bytes: include_bytes!("../assets/js/app.js"),
    },
];

/// Errors returned when resolving an embedded asset path or URI.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AssetError {
    /// Path contained traversal sequences, backslashes, NUL bytes, or invalid prefix.
    PathTraversalRejected,
    /// Path was well-formed but not present in the static allowlist.
    NotFound,
}

/// Normalizes a relative asset path or `zirc://app/...` URI and rejects traversal attempts.
pub fn normalize_asset_path(input: &str) -> Result<&str, AssetError> {
    if input.is_empty() || input.contains('\0') || input.contains('\\') {
        return Err(AssetError::PathTraversalRejected);
    }

    let stripped = input.strip_prefix(INTERNAL_APP_ORIGIN).unwrap_or(input);
    let path = stripped.strip_prefix('/').unwrap_or(stripped);
    let path = path.split(['?', '#']).next().unwrap_or(path);

    if path.is_empty()
        || path.contains("..")
        || path.contains("//")
        || path.contains('%')
        || path.starts_with('/')
    {
        return Err(AssetError::PathTraversalRejected);
    }

    if path
        .split('/')
        .any(|segment| segment.is_empty() || segment == "." || segment == "..")
    {
        return Err(AssetError::PathTraversalRejected);
    }

    Ok(path)
}

/// Looks up an embedded asset by relative path or full `zirc://app/` URI.
pub fn get_asset(input: &str) -> Result<&'static EmbeddedAsset, AssetError> {
    let candidate = if matches!(input, INTERNAL_APP_ORIGIN | "zirc://app" | "/") {
        "index.html"
    } else {
        input
    };
    let normalized = normalize_asset_path(candidate)?;
    ASSET_TABLE
        .iter()
        .find(|asset| asset.path == normalized)
        .ok_or(AssetError::NotFound)
}

/// Returns the static allowlist of all embedded assets.
#[must_use]
pub fn all_assets() -> &'static [EmbeddedAsset] {
    ASSET_TABLE
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_known_assets_by_relative_and_scheme_uri() {
        let index = get_asset("zirc://app/");
        assert!(index.is_ok());
        assert_eq!(index.map(|a| a.path), Ok("index.html"));

        let css = get_asset("styles/tokens.css");
        assert!(css.is_ok());
        assert_eq!(css.map(|a| a.content_type), Ok("text/css; charset=utf-8"));

        let js = get_asset("zirc://app/js/chat.js");
        assert!(js.is_ok());
        assert_eq!(
            js.map(|a| a.content_type),
            Ok("text/javascript; charset=utf-8")
        );

        let icons = get_asset("zirc://app/js/icons.js");
        assert!(icons.is_ok());
        assert_eq!(
            icons.map(|a| a.content_type),
            Ok("text/javascript; charset=utf-8")
        );

        for path in [
            "i18n/pl.js",
            "i18n/en.js",
            "js/i18n.js",
            "js/composer.js",
            "js/context-menu.js",
            "js/icons.js",
            "js/layout.js",
            "js/network-modal.js",
            "js/join-modal.js",
            "js/onboarding.js",
            "js/shortcuts.js",
            "js/settings.js",
            "js/raw-log.js",
            "js/app.js",
            "styles/a11y.css",
        ] {
            assert!(get_asset(path).is_ok(), "missing embedded asset {path}");
        }
    }

    #[test]
    fn rejects_path_traversal_and_malformed_uris() {
        for bad in [
            "",
            "../Cargo.toml",
            "styles/../../etc/passwd",
            "zirc://app/../Cargo.toml",
            "styles\\tokens.css",
            "styles/tokens.css\0.txt",
            "styles/%2e%2e/Cargo.toml",
            "styles//tokens.css",
            "./styles/tokens.css",
        ] {
            assert_eq!(
                get_asset(bad),
                Err(AssetError::PathTraversalRejected),
                "expected traversal rejection for {bad:?}"
            );
        }
    }

    #[test]
    fn returns_not_found_for_unknown_safe_path() {
        assert_eq!(get_asset("js/nonexistent.js"), Err(AssetError::NotFound));
    }

    #[test]
    fn resolves_registered_custom_emoji_and_rejects_bad_ids() {
        assert_eq!(allowed_emoji_mime("cat.PNG"), Some("image/png"));
        assert_eq!(allowed_emoji_mime("wave.webp"), Some("image/webp"));
        assert_eq!(allowed_emoji_mime("party.gif"), Some("image/gif"));
        assert_eq!(allowed_emoji_mime("icon.svg"), Some("image/svg+xml"));
        assert_eq!(allowed_emoji_mime("bad.html"), None);

        assert!(!register_custom_emoji_asset(
            "../evil".to_owned(),
            "image/png",
            vec![1, 2, 3]
        ));
        assert!(!register_custom_emoji_asset(
            "bad-mime".to_owned(),
            "text/html",
            vec![1, 2, 3]
        ));
        assert!(register_custom_emoji_asset(
            "test-pack-1-0".to_owned(),
            "image/png",
            vec![0x89, b'P', b'N', b'G']
        ));
        let asset = get_custom_emoji_asset("zirc://app/emoji/test-pack-1-0");
        assert_eq!(
            asset,
            Ok(DynamicEmojiAsset {
                content_type: "image/png",
                bytes: vec![0x89, b'P', b'N', b'G'],
            })
        );
        assert_eq!(
            get_custom_emoji_asset("zirc://app/emoji/../evil"),
            Err(AssetError::PathTraversalRejected)
        );
        assert_eq!(
            get_custom_emoji_asset("zirc://app/emoji/missing-id"),
            Err(AssetError::NotFound)
        );
    }
}
