//! Zero-dependency IRC text formatting, HTML escaping, deterministic nick hashing,
//! WCAG 2.2 contrast utilities, and offline SVG avatar generation.
//!
//! This crate intentionally knows nothing about WebView or any GUI framework.

#![forbid(unsafe_code)]

mod avatar;
mod emoji;
mod parser;
mod wcag;

use std::borrow::Cow;
use std::fmt;

pub use avatar::generate_avatar_svg;
pub use emoji::{EmojiCatalog, EmojiEntry, EmojiLookup};
pub use parser::{
    MAX_FORMAT_INPUT_LEN, parse_formatted, parse_formatted_with_mentions,
    parse_formatted_with_mentions_and_emoji,
};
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
    /// Unicode emoji sequence.
    Emoji,
    /// Custom emote; [`TextSpan::text`] contains its `:alias:` fallback.
    CustomEmoji,
    /// Literal code span in which emote conversion must not occur.
    Code,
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

/// Presentation options for emoji/emote parsing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EmojiRenderOptions {
    /// Convert complete `:shortcode:` tokens.
    pub shortcodes: bool,
    /// Convert configured ASCII/text emoticons.
    pub ascii_emoticons: bool,
    /// Hide entries marked as NSFW in the catalog.
    pub hide_nsfw: bool,
}

impl Default for EmojiRenderOptions {
    fn default() -> Self {
        Self {
            shortcodes: true,
            ascii_emoticons: false,
            hide_nsfw: true,
        }
    }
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

/// Returns `true` for mIRC/hex formatting control bytes that must survive sanitization.
const fn is_mirc_formatting_code(ch: char) -> bool {
    matches!(
        ch as u32,
        0x02 | 0x03 | 0x04 | 0x0F | 0x11 | 0x16 | 0x1D | 0x1E | 0x1F
    )
}

/// Returns `true` for Unicode Bidi override/isolate and mark controls removed from remote text.
///
/// Zero-width joiner/non-joiner (`U+200C`/`U+200D`) and variation selectors (`U+FE0F`)
/// are intentionally preserved so emoji sequences survive intact.
const fn is_bidi_control(ch: char) -> bool {
    matches!(
        ch as u32,
        0x061C | 0x200E | 0x200F | 0x202A..=0x202E | 0x2066..=0x2069
    )
}

/// Returns `true` when `ch` would be removed or replaced by [`sanitize_remote_text`].
fn needs_remote_sanitization(ch: char) -> bool {
    if ch == '\u{1B}' || matches!(ch, '\t' | '\r' | '\n') {
        return true;
    }
    let code = ch as u32;
    if code <= 0x1F {
        return !is_mirc_formatting_code(ch);
    }
    if code == 0x7F || (0x80..=0x9F).contains(&code) {
        return true;
    }
    is_bidi_control(ch)
}

/// Sanitizes untrusted remote text for display, logging, and export in one linear pass.
///
/// Removes full ANSI/VT escape sequences (CSI, OSC/string sequences, two-byte and
/// intermediate escapes, and lone `ESC`), C0 controls (except mIRC formatting codes
/// `0x02/0x03/0x04/0x0F/0x11/0x16/0x1D/0x1E/0x1F`), `DEL`, C1 controls, and Unicode
/// Bidi overrides/isolates/marks. Tabs and line breaks are normalized to a single
/// space; emoji ZWJ sequences and variation selectors are preserved.
#[must_use]
pub fn sanitize_remote_text(input: &str) -> String {
    sanitize_remote_cow(input).into_owned()
}

/// Cow-backed implementation of [`sanitize_remote_text`] used internally by the parser
/// to avoid an allocation when the input is already clean.
pub(crate) fn sanitize_remote_cow(input: &str) -> Cow<'_, str> {
    if !input.chars().any(needs_remote_sanitization) {
        return Cow::Borrowed(input);
    }
    let mut out = String::with_capacity(input.len());
    let mut chars = input.chars().peekable();
    while let Some(ch) = chars.next() {
        let code = ch as u32;
        if ch == '\u{1B}' {
            skip_escape_sequence(&mut chars);
            continue;
        }
        if matches!(ch, '\t' | '\r' | '\n') {
            out.push(' ');
            continue;
        }
        if code <= 0x1F {
            if is_mirc_formatting_code(ch) {
                out.push(ch);
            }
            continue;
        }
        if code == 0x7F || (0x80..=0x9F).contains(&code) {
            continue;
        }
        if is_bidi_control(ch) {
            continue;
        }
        out.push(ch);
    }
    Cow::Owned(out)
}

/// Consumes an escape sequence after the leading `ESC` has already been removed.
fn skip_escape_sequence(chars: &mut std::iter::Peekable<std::str::Chars<'_>>) {
    let Some(&next) = chars.peek() else {
        return;
    };
    match next {
        '[' => {
            chars.next();
            // CSI: parameter/intermediate bytes followed by a final byte 0x40..=0x7E.
            for ch in chars.by_ref() {
                if (0x40..=0x7E).contains(&(ch as u32)) {
                    break;
                }
            }
        }
        ']' | 'P' | 'X' | '^' | '_' => {
            chars.next();
            // OSC/DCS/SOS/PM/APC strings end at BEL or ST (ESC \\).
            skip_string_sequence(chars);
        }
        ch if (0x20..=0x2F).contains(&(ch as u32)) => {
            // ESC with intermediate bytes, terminated by a final byte 0x30..=0x7E.
            while let Some(&intermediate) = chars.peek() {
                if (0x20..=0x2F).contains(&(intermediate as u32)) {
                    chars.next();
                } else {
                    break;
                }
            }
            if let Some(&final_byte) = chars.peek() {
                if (0x30..=0x7E).contains(&(final_byte as u32)) {
                    chars.next();
                }
            }
        }
        ch if (0x40..=0x7E).contains(&(ch as u32)) => {
            chars.next();
        }
        _ => {
            // Malformed escape followed by a control/non-ASCII char: drop only the ESC.
        }
    }
}

/// Consumes a BEL/ST-terminated control string (OSC, DCS, SOS, PM, APC).
fn skip_string_sequence(chars: &mut std::iter::Peekable<std::str::Chars<'_>>) {
    while let Some(ch) = chars.next() {
        if ch == '\u{07}' {
            break;
        }
        if ch == '\u{1B}' && chars.peek() == Some(&'\\') {
            chars.next();
            break;
        }
    }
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
    fn strips_ansi_control_and_bidi_from_remote_text() {
        assert_eq!(sanitize_remote_text("\x1B[31mred\x1B[0m"), "red");
        assert_eq!(sanitize_remote_text("\x1B]0;title\x07safe"), "safe");
        assert_eq!(sanitize_remote_text("\x1B]0;title\x1B\\safe"), "safe");
        assert_eq!(sanitize_remote_text("\x1B[2Jclear"), "clear");
        assert_eq!(sanitize_remote_text("\x1B(Bascii"), "ascii");
        assert_eq!(sanitize_remote_text("\x1B"), "");
        assert_eq!(sanitize_remote_text("trailing\x1B"), "trailing");
        assert_eq!(sanitize_remote_text("a\x07b\x7Fc\u{0085}d"), "abcd");
        assert_eq!(
            sanitize_remote_text("a\u{202E}b\u{2066}c\u{2069}d\u{061C}"),
            "abcd"
        );
        assert_eq!(sanitize_remote_text("tab\there"), "tab here");
        assert_eq!(sanitize_remote_text("line1\r\nline2"), "line1  line2");
    }

    #[test]
    fn sanitize_preserves_mirc_codes_and_emoji_clusters() {
        let formatted = "\x02bold\x02 \x1Dital\x1D \x0304red\x0F \x04112233hex\x0F";
        assert_eq!(sanitize_remote_text(formatted), formatted);
        let emoji = "👨‍👩‍👧‍👦 ❤️ zażółć";
        assert_eq!(sanitize_remote_text(emoji), emoji);
    }

    #[test]
    fn parses_formatted_strips_ansi_and_bidi_but_keeps_mirc() {
        let input = "\x1B[31m\x02red\x02\x1B]0;title\x07\u{202E} \x0304blue\x0F";
        let spans = parse_formatted(input, ThemeId::ModernDark).unwrap();
        let plain: String = spans.iter().map(|span| span.text.as_str()).collect();
        assert_eq!(plain, "red blue");
        assert!(spans.iter().all(|span| {
            !span
                .text
                .chars()
                .any(|ch| ch == '\u{1B}' || ch == '\u{07}' || ch == '\u{202E}')
        }));
        assert!(
            spans
                .iter()
                .any(|span| span.text == "red" && span.style.bold)
        );
        assert!(
            spans
                .iter()
                .any(|span| span.text == "blue" && span.style.fg.is_some())
        );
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
