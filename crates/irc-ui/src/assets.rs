//! Embedded offline assets served exclusively under the `zirc://app/` scheme.
//!
//! No local HTTP server or filesystem traversal is ever performed.

use crate::INTERNAL_APP_ORIGIN;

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
}
