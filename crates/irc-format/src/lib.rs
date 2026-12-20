//! Zero-dependency IRC text formatting, HTML escaping, deterministic nick hashing,
//! WCAG 2.2 contrast utilities, and offline SVG avatar generation.
//!
//! This crate intentionally knows nothing about WebView or any GUI framework.

#![forbid(unsafe_code)]

mod avatar;
mod parser;
mod wcag;

use std::fmt;

pub use avatar::generate_avatar_svg;
pub use parser::{MAX_FORMAT_INPUT_LEN, parse_formatted, parse_formatted_with_mentions};
pub use wcag::{
    ThemePalette, contrast_ratio, ensure_min_contrast, hash_nick_fnv1a, min_contrast_for_theme,
    mirc_color, nick_color, normalize_nick, relative_luminance, theme_palette,
};

/// Standard sRGB color triplet.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rgb {
    /// Red channel (0..=255).
    pub r: u8,
    /// Green channel (0..=255).
    pub g: u8,
    /// Blue channel (0..=255).
    pub b: u8,
}

impl Rgb {
    /// Creates a new sRGB color.
    #[must_use]
    pub const fn new(r: u8, g: u8, b: u8) -> Self {
        Self { r, g, b }
    }
}

/// Built-in DFSG-clean visual themes defined in `docs/ux-design-system.md`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ThemeId {
    /// Modern dark palette.
    #[default]
    ModernDark,
    /// Clean light palette.
    CleanLight,
    /// Soft slate / twilight palette.
    SoftSlate,
    /// WCAG AAA high-contrast palette.
    HighContrast,
}

/// Inline text styling attributes decoded from mIRC/hex control codes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct TextStyle {
    /// Bold (`0x02`).
    pub bold: bool,
    /// Italic (`0x1D`).
    pub italic: bool,
    /// Underline (`0x1F`).
    pub underline: bool,
    /// Strikethrough (`0x1E`).
    pub strikethrough: bool,
    /// Monospace (`0x11`).
    pub monospace: bool,
    /// Optional WCAG-safe foreground color.
    pub fg: Option<Rgb>,
    /// Optional WCAG-safe background color.
    pub bg: Option<Rgb>,
}

/// Semantic kind of a parsed text span.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SpanKind {
    /// Plain formatted text.
    Text,
    /// Validated `http://` or `https://` hyperlink.
    Url,
    /// Channel reference (`#channel`, `&channel`).
    Channel,
    /// Mention of a nickname (`@nick` or active user nick).
    Mention,
}

/// Pure semantic span emitted by the formatter for any UI backend.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TextSpan {
    /// Semantic role of this span.
    pub kind: SpanKind,
    /// Unescaped UTF-8 text content (UI must render as text node or via [`escape_html`]).
    pub text: String,
    /// Formatting flags and optional colors.
    pub style: TextStyle,
}

/// Errors returned by formatting helpers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FormatError {
    /// Input text exceeded maximum supported byte length.
    InputTooLong {
        /// Observed length.
        actual: usize,
        /// Hard maximum.
        max: usize,
    },
}

impl fmt::Display for FormatError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InputTooLong { actual, max } => {
                write!(f, "format input length {actual} exceeds limit {max}")
            }
        }
    }
}

impl std::error::Error for FormatError {}

/// Escapes all HTML-sensitive characters so untrusted IRC data can never inject markup.
#[must_use]
pub fn escape_html(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#x27;"),
            '/' => out.push_str("&#x2F;"),
            _ => out.push(ch),
        }
    }
    out
}

/// Validates that an external URL uses strictly `http://` or `https://` and has no control/Bidi chars.
#[must_use]
pub fn sanitize_external_url(url: &str) -> Option<&str> {
    let trimmed = url.trim();
    let lower_ok = trimmed
        .get(..7)
        .is_some_and(|p| p.eq_ignore_ascii_case("http://"))
        || trimmed
            .get(..8)
            .is_some_and(|p| p.eq_ignore_ascii_case("https://"));
    if !lower_ok {
        return None;
    }
    for ch in trimmed.chars() {
        let code = ch as u32;
        let is_control = ch.is_control();
        let is_bidi = matches!(code, 0x202A..=0x202E | 0x2066..=0x2069 | 0x061C | 0x200E | 0x200F);
        if is_control || is_bidi || ch.is_whitespace() {
            return None;
        }
    }
    Some(trimmed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn escapes_xss_payload() {
        let payload = r#"<script>alert("xss")</script>"#;
        let escaped = escape_html(payload);
        assert!(!escaped.contains('<'));
        assert!(!escaped.contains('>'));
        assert!(!escaped.contains('"'));
        assert_eq!(
            escaped,
            "&lt;script&gt;alert(&quot;xss&quot;)&lt;&#x2F;script&gt;"
        );
    }

    #[test]
    fn computes_wcag_contrast_bounds() {
        let ratio = contrast_ratio(Rgb::new(0, 0, 0), Rgb::new(255, 255, 255));
        assert!((ratio - 21.0).abs() < 1e-6);

        let dark_bg = Rgb::new(0x1E, 0x22, 0x2B);
        let dark_fg = Rgb::new(0xED, 0xF1, 0xF7);
        assert!(contrast_ratio(dark_fg, dark_bg) >= 4.5);
    }

    #[test]
    fn sanitizes_external_urls() {
        assert_eq!(
            sanitize_external_url("https://example.org/rust"),
            Some("https://example.org/rust")
        );
        assert_eq!(
            sanitize_external_url("http://example.org/page"),
            Some("http://example.org/page")
        );
        assert_eq!(sanitize_external_url("javascript:alert(1)"), None);
        assert_eq!(sanitize_external_url("data:text/html,<script>"), None);
        assert_eq!(sanitize_external_url("file:///etc/passwd"), None);
        assert_eq!(
            sanitize_external_url("https://example.org/\u{202E}evil"),
            None
        );
        assert_eq!(
            sanitize_external_url("https://example.org/\u{2066}bidi"),
            None
        );
        assert_eq!(sanitize_external_url("https://example.org/\x07bell"), None);
    }

    #[test]
    fn parses_all_mirc_and_hex_codes() {
        let input = "\x02bold\x02 \x1Dital\x1D \x1Funder\x1F \x1Estrike\x1E \x11mono\x11 \x16rev\x16 \x0304red\x0F \x0350ext\x0F \x04112233hex\x0F";
        let spans = parse_formatted(input, ThemeId::ModernDark).unwrap();
        assert!(spans.iter().any(|s| s.text == "bold" && s.style.bold));
        assert!(spans.iter().any(|s| s.text == "ital" && s.style.italic));
        assert!(spans.iter().any(|s| s.text == "under" && s.style.underline));
        assert!(
            spans
                .iter()
                .any(|s| s.text == "strike" && s.style.strikethrough)
        );
        assert!(spans.iter().any(|s| s.text == "mono" && s.style.monospace));
        assert!(
            spans
                .iter()
                .any(|s| s.text == "rev" && s.style.fg.is_some() && s.style.bg.is_some())
        );
        assert!(
            spans
                .iter()
                .any(|s| s.text == "red" && s.style.fg.is_some())
        );
        let ext = spans.iter().find(|s| s.text == "ext").unwrap();
        let bg = theme_palette(ThemeId::ModernDark).bg_chat;
        assert!(contrast_ratio(ext.style.fg.unwrap(), bg) >= 4.5);
        let hex = spans.iter().find(|s| s.text == "hex").unwrap();
        assert!(contrast_ratio(hex.style.fg.unwrap(), bg) >= 4.5);
    }

    #[test]
    fn tokenizes_urls_with_balanced_parens_channels_and_mentions() {
        let input = "See (https://en.wikipedia.org/wiki/Rust_(programming_language)). Join #rust-pl &local, ping @alice or bob!";
        let spans = parse_formatted_with_mentions(input, ThemeId::ModernDark, Some("bob")).unwrap();

        assert!(spans.iter().any(|s| {
            s.kind == SpanKind::Url
                && s.text == "https://en.wikipedia.org/wiki/Rust_(programming_language)"
        }));
        assert!(
            spans
                .iter()
                .any(|s| s.kind == SpanKind::Channel && s.text == "#rust-pl")
        );
        assert!(
            spans
                .iter()
                .any(|s| s.kind == SpanKind::Channel && s.text == "&local")
        );
        assert!(
            spans
                .iter()
                .any(|s| s.kind == SpanKind::Mention && s.text == "@alice")
        );
        assert!(
            spans
                .iter()
                .any(|s| s.kind == SpanKind::Mention && s.text == "bob")
        );
    }

    #[test]
    fn rejects_oversized_input() {
        let big = "a".repeat(MAX_FORMAT_INPUT_LEN + 1);
        assert_eq!(
            parse_formatted(&big, ThemeId::ModernDark),
            Err(FormatError::InputTooLong {
                actual: MAX_FORMAT_INPUT_LEN + 1,
                max: MAX_FORMAT_INPUT_LEN,
            })
        );
    }

    #[test]
    fn normalizes_and_hashes_nicks_deterministically() {
        assert_eq!(normalize_nick("Alice_"), "alice");
        assert_eq!(normalize_nick("ALICE|away"), "alice");
        assert_eq!(hash_nick_fnv1a("Alice"), hash_nick_fnv1a("alice_"));
        assert_eq!(hash_nick_fnv1a("Alice|away"), hash_nick_fnv1a("ALICE"));
    }

    #[test]
    fn all_themes_meet_wcag_contrast_requirements() {
        let themes = [
            ThemeId::ModernDark,
            ThemeId::CleanLight,
            ThemeId::SoftSlate,
            ThemeId::HighContrast,
        ];
        for theme in themes {
            let p = theme_palette(theme);
            let min = min_contrast_for_theme(theme);

            for (idx, fg) in p.mirc.iter().enumerate() {
                let ratio = contrast_ratio(*fg, p.bg_chat);
                assert!(
                    ratio >= min,
                    "theme {theme:?} mIRC {idx:02} contrast {ratio:.2} < {min:.1}"
                );
            }
            for (idx, fg) in p.nick_colors.iter().enumerate() {
                let r_chat = contrast_ratio(*fg, p.bg_chat);
                assert!(
                    r_chat >= min,
                    "theme {theme:?} nick {idx} vs bg_chat contrast {r_chat:.2} < {min:.1}"
                );
                let r_mention = contrast_ratio(*fg, p.bg_mention);
                assert!(
                    r_mention >= 4.5,
                    "theme {theme:?} nick {idx} vs bg_mention contrast {r_mention:.2} < 4.5"
                );
            }
        }
    }

    #[test]
    fn ensure_min_contrast_lifts_unreadable_color() {
        let bg = Rgb::new(0x1E, 0x22, 0x2B);
        let unreadable = Rgb::new(0x20, 0x24, 0x2D);
        let fixed = ensure_min_contrast(unreadable, bg, 4.5);
        assert!(contrast_ratio(fixed, bg) >= 4.5);
    }

    #[test]
    fn generates_deterministic_offline_svg_avatar() {
        let svg1 = generate_avatar_svg("alice", ThemeId::ModernDark, 40);
        let svg2 = generate_avatar_svg("ALICE|away", ThemeId::ModernDark, 40);
        assert_eq!(svg1, svg2);
        assert!(svg1.starts_with("<svg "));
        assert!(svg1.contains(">AL</text>"));
        assert!(!svg1.contains("http://example"));
        assert!(!svg1.contains("https://"));
    }
}
