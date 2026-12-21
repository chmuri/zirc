//! mIRC/hex formatting parser and regex-free semantic tokenizer.

use crate::wcag::{ensure_min_contrast, min_contrast_for_theme, mirc_color, theme_palette};
use crate::{
    FormatError, Rgb, SpanKind, TextSpan, TextStyle, ThemeId, sanitize_external_url,
    sanitize_remote_cow,
};

/// Hard upper bound on formatted input byte length to prevent unbounded allocations.
pub const MAX_FORMAT_INPUT_LEN: usize = 65_536;

/// Parses IRC mIRC/hex formatting codes and tokenizes URLs, channels, and `@mentions`.
///
/// # Errors
/// Returns [`FormatError::InputTooLong`] if `input.len() > MAX_FORMAT_INPUT_LEN`.
pub fn parse_formatted(input: &str, theme: ThemeId) -> Result<Vec<TextSpan>, FormatError> {
    parse_formatted_with_mentions(input, theme, None)
}

/// Parses IRC mIRC/hex formatting codes and tokenizes URLs, channels, `@mentions`,
/// and optional active user nick mentions on word boundaries.
///
/// # Errors
/// Returns [`FormatError::InputTooLong`] if `input.len() > MAX_FORMAT_INPUT_LEN`.
pub fn parse_formatted_with_mentions(
    input: &str,
    theme: ThemeId,
    active_nick: Option<&str>,
) -> Result<Vec<TextSpan>, FormatError> {
    parse_formatted_with_mentions_and_emoji(
        input,
        theme,
        active_nick,
        crate::EmojiRenderOptions::default(),
    )
}

/// Parses IRC formatting and optional emoji/emote presentation.
///
/// # Errors
/// Returns [`FormatError::InputTooLong`] if `input.len() > MAX_FORMAT_INPUT_LEN`.
pub fn parse_formatted_with_mentions_and_emoji(
    input: &str,
    theme: ThemeId,
    active_nick: Option<&str>,
    emoji_options: crate::EmojiRenderOptions,
) -> Result<Vec<TextSpan>, FormatError> {
    if input.len() > MAX_FORMAT_INPUT_LEN {
        return Err(FormatError::InputTooLong {
            actual: input.len(),
            max: MAX_FORMAT_INPUT_LEN,
        });
    }

    // Sanitize ANSI/control/Bidi while preserving mIRC formatting codes before tokenizing.
    let sanitized = sanitize_remote_cow(input);
    let input = sanitized.as_ref();

    let palette = theme_palette(theme);
    let min_contrast = min_contrast_for_theme(theme);

    let mut style = TextStyle::default();
    let mut reverse = false;
    let mut spans: Vec<TextSpan> = Vec::new();
    let mut buf = String::new();
    let bytes = input.as_bytes();
    let mut idx = 0usize;

    while idx < bytes.len() {
        let b = bytes[idx];
        match b {
            0x02 => {
                flush_text(
                    &mut spans,
                    &mut buf,
                    style,
                    reverse,
                    theme,
                    active_nick,
                    emoji_options,
                );
                style.bold = !style.bold;
                idx += 1;
            }
            0x1D => {
                flush_text(
                    &mut spans,
                    &mut buf,
                    style,
                    reverse,
                    theme,
                    active_nick,
                    emoji_options,
                );
                style.italic = !style.italic;
                idx += 1;
            }
            0x1F => {
                flush_text(
                    &mut spans,
                    &mut buf,
                    style,
                    reverse,
                    theme,
                    active_nick,
                    emoji_options,
                );
                style.underline = !style.underline;
                idx += 1;
            }
            0x1E => {
                flush_text(
                    &mut spans,
                    &mut buf,
                    style,
                    reverse,
                    theme,
                    active_nick,
                    emoji_options,
                );
                style.strikethrough = !style.strikethrough;
                idx += 1;
            }
            0x11 => {
                flush_text(
                    &mut spans,
                    &mut buf,
                    style,
                    reverse,
                    theme,
                    active_nick,
                    emoji_options,
                );
                style.monospace = !style.monospace;
                idx += 1;
            }
            0x16 => {
                flush_text(
                    &mut spans,
                    &mut buf,
                    style,
                    reverse,
                    theme,
                    active_nick,
                    emoji_options,
                );
                reverse = !reverse;
                idx += 1;
            }
            0x0F => {
                flush_text(
                    &mut spans,
                    &mut buf,
                    style,
                    reverse,
                    theme,
                    active_nick,
                    emoji_options,
                );
                style = TextStyle::default();
                reverse = false;
                idx += 1;
            }
            0x03 => {
                flush_text(
                    &mut spans,
                    &mut buf,
                    style,
                    reverse,
                    theme,
                    active_nick,
                    emoji_options,
                );
                let (fg, bg, consumed) = parse_mirc_color_seq(&bytes[idx + 1..]);
                match (fg, bg) {
                    (None, None) if consumed == 0 => {
                        style.fg = None;
                        style.bg = None;
                    }
                    (fg_opt, bg_opt) => {
                        if let Some(code) = fg_opt {
                            style.fg = mirc_color(code, theme);
                        }
                        if let Some(code) = bg_opt {
                            style.bg = if code == 99 {
                                None
                            } else {
                                mirc_color(code, theme)
                            };
                        }
                        if let (Some(fg_c), Some(bg_c)) = (style.fg, style.bg) {
                            style.fg = Some(ensure_min_contrast(fg_c, bg_c, min_contrast));
                        }
                    }
                }
                idx += 1 + consumed;
            }
            0x04 => {
                flush_text(
                    &mut spans,
                    &mut buf,
                    style,
                    reverse,
                    theme,
                    active_nick,
                    emoji_options,
                );
                let (fg, bg, consumed) = parse_hex_color_seq(&bytes[idx + 1..]);
                if consumed == 0 {
                    style.fg = None;
                    style.bg = None;
                } else {
                    if let Some(fg_rgb) = fg {
                        let target_bg = style.bg.unwrap_or(palette.bg_chat);
                        style.fg = Some(ensure_min_contrast(fg_rgb, target_bg, min_contrast));
                    }
                    if let Some(bg_rgb) = bg {
                        style.bg = Some(bg_rgb);
                        if let Some(fg_rgb) = style.fg {
                            style.fg = Some(ensure_min_contrast(fg_rgb, bg_rgb, min_contrast));
                        }
                    }
                }
                idx += 1 + consumed;
            }
            _ => {
                if let Some(ch) = input.get(idx..).and_then(|s| s.chars().next()) {
                    buf.push(ch);
                    idx += ch.len_utf8();
                } else {
                    idx += 1;
                }
            }
        }
    }

    flush_text(
        &mut spans,
        &mut buf,
        style,
        reverse,
        theme,
        active_nick,
        emoji_options,
    );
    Ok(spans)
}

fn parse_mirc_color_seq(rest: &[u8]) -> (Option<u8>, Option<u8>, usize) {
    let (fg, mut pos) = parse_up_to_two_digits(rest, 0);
    if fg.is_none() {
        return (None, None, 0);
    }
    let mut bg = None;
    if rest.get(pos) == Some(&b',') {
        let (bg_val, end_pos) = parse_up_to_two_digits(rest, pos + 1);
        if bg_val.is_some() {
            bg = bg_val;
            pos = end_pos;
        }
    }
    (fg, bg, pos)
}

fn parse_up_to_two_digits(bytes: &[u8], start: usize) -> (Option<u8>, usize) {
    let d1 = match bytes.get(start) {
        Some(b) if b.is_ascii_digit() => b - b'0',
        _ => return (None, start),
    };
    if let Some(b2) = bytes.get(start + 1).filter(|b| b.is_ascii_digit()) {
        let val = d1 * 10 + (b2 - b'0');
        (Some(val), start + 2)
    } else {
        (Some(d1), start + 1)
    }
}

fn parse_hex_color_seq(rest: &[u8]) -> (Option<Rgb>, Option<Rgb>, usize) {
    let Some(fg) = parse_hex6(rest, 0) else {
        return (None, None, 0);
    };
    let mut pos = 6;
    let mut bg = None;
    if rest.get(pos) == Some(&b',') {
        if let Some(bg_rgb) = parse_hex6(rest, pos + 1) {
            bg = Some(bg_rgb);
            pos += 7;
        }
    }
    (Some(fg), bg, pos)
}

fn parse_hex6(bytes: &[u8], start: usize) -> Option<Rgb> {
    let slice = bytes.get(start..start + 6)?;
    let r = hex_byte(slice[0], slice[1])?;
    let g = hex_byte(slice[2], slice[3])?;
    let b = hex_byte(slice[4], slice[5])?;
    Some(Rgb::new(r, g, b))
}

fn hex_byte(hi: u8, lo: u8) -> Option<u8> {
    Some((hex_digit(hi)? << 4) | hex_digit(lo)?)
}

const fn hex_digit(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn resolve_style(style: TextStyle, reverse: bool, theme: ThemeId) -> TextStyle {
    if !reverse {
        return style;
    }
    let palette = theme_palette(theme);
    let fg = style.fg.unwrap_or(palette.text_primary);
    let bg = style.bg.unwrap_or(palette.bg_chat);
    TextStyle {
        fg: Some(bg),
        bg: Some(fg),
        ..style
    }
}

fn flush_text(
    spans: &mut Vec<TextSpan>,
    buf: &mut String,
    style: TextStyle,
    reverse: bool,
    theme: ThemeId,
    active_nick: Option<&str>,
    emoji_options: crate::EmojiRenderOptions,
) {
    if buf.is_empty() {
        return;
    }
    let effective = resolve_style(style, reverse, theme);
    tokenize_into(spans, buf, effective, active_nick, emoji_options);
    buf.clear();
}

fn tokenize_into(
    spans: &mut Vec<TextSpan>,
    text: &str,
    style: TextStyle,
    active_nick: Option<&str>,
    emoji_options: crate::EmojiRenderOptions,
) {
    let mut plain = String::new();
    let mut i = 0usize;
    let bytes = text.as_bytes();

    while i < bytes.len() {
        let rest = &text[i..];

        if emoji_options.shortcodes && rest.starts_with(':') && is_token_boundary_before(text, i) {
            if let Some(end) = rest[1..].find(':').map(|relative| relative + 1) {
                let alias = &rest[1..end];
                if !alias.is_empty()
                    && alias.len() <= 64
                    && alias
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'+'))
                    && is_token_boundary_after(rest, end + 1)
                {
                    if let Some(entry) = crate::EmojiCatalog::lookup(alias) {
                        if !emoji_options.hide_nsfw || !entry.nsfw {
                            push_span(spans, SpanKind::Text, &mut plain, style);
                            spans.push(TextSpan {
                                kind: SpanKind::Emoji,
                                text: entry.sequence.to_owned(),
                                style,
                            });
                            i += end + 1;
                            continue;
                        }
                    }
                }
            }
        }

        if emoji_options.ascii_emoticons {
            let ascii = [
                ("(╯°□°）╯︵ ┻━┻", "(╯°□°）╯︵ ┻━┻"),
                ("¯\\_(ツ)_/¯", "¯\\_(ツ)_/¯"),
                (":'-(", "😢"),
                (":'(", "😢"),
                ("O:-)", "😇"),
                ("O:)", "😇"),
                ("o:-)", "😇"),
                ("o:)", "😇"),
                (">:-)", "😈"),
                (">:)", "😈"),
                (">:-(", "😠"),
                (">:(", "😠"),
                ("3:)", "😈"),
                (":-)", "🙂"),
                (":)", "🙂"),
                ("=)", "🙂"),
                ("(-:", "🙂"),
                ("(:", "🙂"),
                (":-(", "🙁"),
                (":(", "🙁"),
                ("=(", "🙁"),
                (")-:", "🙁"),
                ("):", "🙁"),
                (":-D", "😄"),
                (":D", "😄"),
                ("=D", "😄"),
                (";-)", "😉"),
                (";)", "😉"),
                (";D", "😉"),
                (";-P", "😜"),
                (";-p", "😜"),
                (";P", "😜"),
                (";p", "😜"),
                (":-P", "😛"),
                (":-p", "😛"),
                (":P", "😛"),
                (":p", "😛"),
                ("=P", "😛"),
                ("=p", "😛"),
                ("XD", "😆"),
                ("xD", "😆"),
                ("Xd", "😆"),
                ("xd", "😆"),
                ("</3", "💔"),
                ("<3", "❤️"),
                (":-*", "😘"),
                (":*", "😘"),
                ("B-)", "😎"),
                ("B)", "😎"),
                ("8-)", "😎"),
                ("8)", "😎"),
                ("o:", "😇"),
                ("O:", "😇"),
                (":-/", "😕"),
                (":/", "😕"),
                (":-\\", "😕"),
                (":\\", "😕"),
                (":-|", "😐"),
                (":|", "😐"),
                (":-O", "😮"),
                (":-o", "😮"),
                (":O", "😮"),
                (":o", "😮"),
                ("D:", "😦"),
                (":-S", "😖"),
                (":-s", "😖"),
                (":S", "😖"),
                (":s", "😖"),
                (":-3", "😺"),
                (":3", "😺"),
                ("^_^", "😊"),
                ("^-^", "😊"),
                ("-_-", "😑"),
                ("T_T", "😭"),
                ("o_O", "🤨"),
                ("O_o", "🤨"),
                ("o_o", "😳"),
            ];
            let mut matched: Option<(usize, &str, &str)> = None;
            for &(surface, replacement) in &ascii {
                if rest.starts_with(surface)
                    && is_token_boundary_before(text, i)
                    && is_token_boundary_after(rest, surface.len())
                {
                    let len = surface.len();
                    if matched.is_none_or(|(old_len, _, _)| len > old_len) {
                        matched = Some((len, surface, replacement));
                    }
                }
            }
            if let Some((len, surface, replacement)) = matched {
                if !(rest.starts_with(r"C:\") || rest.starts_with("/usr/bin/"))
                    && !is_in_url(text, i)
                    && !is_in_email(text, i)
                    && !is_in_time(text, i)
                    && !is_in_code_span(text, i)
                {
                    push_span(spans, SpanKind::Text, &mut plain, style);
                    let kind = if replacement == surface {
                        SpanKind::Text
                    } else {
                        SpanKind::Emoji
                    };
                    spans.push(TextSpan {
                        kind,
                        text: replacement.to_owned(),
                        style,
                    });
                    i += len;
                    continue;
                }
            }
        }

        // 1. URLs: http:// or https://
        if (rest.starts_with("http://") || rest.starts_with("https://"))
            && is_token_boundary_before(text, i)
        {
            let raw_len = rest
                .find(|c: char| c.is_whitespace() || c.is_control())
                .unwrap_or(rest.len());
            let candidate = &rest[..raw_len];
            let trimmed = trim_url_trailing(candidate);
            if let Some(valid) = sanitize_external_url(trimmed) {
                push_span(spans, SpanKind::Text, &mut plain, style);
                spans.push(TextSpan {
                    kind: SpanKind::Url,
                    text: valid.to_owned(),
                    style,
                });
                i += valid.len();
                continue;
            }
        }

        // 2. Channels: #channel or &channel
        if (bytes[i] == b'#' || bytes[i] == b'&') && is_token_boundary_before(text, i) {
            let chan_len = scan_channel_len(rest);
            if chan_len > 1 {
                push_span(spans, SpanKind::Text, &mut plain, style);
                spans.push(TextSpan {
                    kind: SpanKind::Channel,
                    text: rest[..chan_len].to_owned(),
                    style,
                });
                i += chan_len;
                continue;
            }
        }

        // 3. Explicit @mention
        if bytes[i] == b'@' && is_token_boundary_before(text, i) {
            let nick_len = scan_nick_len(&rest[1..]);
            if nick_len > 0 {
                let total = 1 + nick_len;
                push_span(spans, SpanKind::Text, &mut plain, style);
                spans.push(TextSpan {
                    kind: SpanKind::Mention,
                    text: rest[..total].to_owned(),
                    style,
                });
                i += total;
                continue;
            }
        }

        // 4. Active nick on word boundary
        if let Some(nick) = active_nick {
            if !nick.is_empty()
                && is_token_boundary_before(text, i)
                && rest.len() >= nick.len()
                && rest.is_char_boundary(nick.len())
                && rest[..nick.len()].eq_ignore_ascii_case(nick)
                && is_token_boundary_after(rest, nick.len())
            {
                push_span(spans, SpanKind::Text, &mut plain, style);
                spans.push(TextSpan {
                    kind: SpanKind::Mention,
                    text: rest[..nick.len()].to_owned(),
                    style,
                });
                i += nick.len();
                continue;
            }
        }

        if let Some(ch) = rest.chars().next() {
            plain.push(ch);
            i += ch.len_utf8();
        } else {
            break;
        }
    }

    push_span(spans, SpanKind::Text, &mut plain, style);
}

fn push_span(spans: &mut Vec<TextSpan>, kind: SpanKind, text: &mut String, style: TextStyle) {
    if !text.is_empty() {
        spans.push(TextSpan {
            kind,
            text: std::mem::take(text),
            style,
        });
    }
}

fn is_token_boundary_before(text: &str, idx: usize) -> bool {
    if idx == 0 {
        return true;
    }
    text[..idx]
        .chars()
        .next_back()
        .is_none_or(|c| !c.is_alphanumeric() && c != '_' && c != '-')
}

fn is_in_url(text: &str, idx: usize) -> bool {
    let prefix = &text[..idx];
    prefix
        .rsplit_once(|ch: char| ch.is_whitespace())
        .is_some_and(|(_, last)| {
            last.starts_with("http://")
                || last.starts_with("https://")
                || last.starts_with("ftp://")
        })
        || prefix.rsplit_once(|ch: char| ch.is_whitespace()).is_none()
            && (prefix.starts_with("http://")
                || prefix.starts_with("https://")
                || prefix.starts_with("ftp://"))
}

fn is_in_email(text: &str, idx: usize) -> bool {
    let prefix = &text[..idx];
    let Some(last_start) = prefix.rfind(|ch: char| ch.is_whitespace()) else {
        return prefix.contains('@') && prefix.find('@').is_some_and(|at| at > 0);
    };
    prefix[last_start + 1..].contains('@')
}

fn is_in_time(text: &str, idx: usize) -> bool {
    let prefix = &text[..idx];
    let start = prefix
        .rfind(|ch: char| ch.is_whitespace())
        .map_or(0, |pos| pos + 1);
    prefix.as_bytes()[start..]
        .iter()
        .filter(|b| **b == b':')
        .count()
        > 0
        && prefix[start..]
            .chars()
            .all(|ch| ch.is_ascii_digit() || ch == ':')
}

fn is_in_code_span(text: &str, idx: usize) -> bool {
    let before = &text[..idx];
    let mut backticks = 0usize;
    let mut fences = 0usize;
    let mut chars = before.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '`' {
            let mut run = 1usize;
            while chars.peek() == Some(&'`') {
                chars.next();
                run += 1;
            }
            if run >= 3 {
                fences ^= 1;
            } else {
                backticks ^= 1;
            }
        }
    }
    backticks != 0 || fences != 0
}

fn is_token_boundary_after(text: &str, idx: usize) -> bool {
    if idx >= text.len() {
        return true;
    }
    text[idx..]
        .chars()
        .next()
        .is_none_or(|c| !c.is_alphanumeric() && c != '_' && c != '-')
}

fn scan_channel_len(s: &str) -> usize {
    let mut len = 1; // skip leading # or &
    for ch in s[1..].chars() {
        if ch.is_whitespace() || ch.is_control() || matches!(ch, ',' | ':' | ';' | ')' | ']' | '>')
        {
            break;
        }
        len += ch.len_utf8();
    }
    len
}

fn scan_nick_len(s: &str) -> usize {
    let mut len = 0;
    for ch in s.chars() {
        if ch.is_ascii_alphanumeric()
            || matches!(ch, '-' | '_' | '[' | ']' | '\\' | '`' | '^' | '{' | '}')
        {
            len += ch.len_utf8();
        } else {
            break;
        }
    }
    len
}

/// Trims trailing sentence punctuation while preserving balanced parentheses
/// (e.g., `https://en.wikipedia.org/wiki/Rust_(programming_language)`).
fn trim_url_trailing(url: &str) -> &str {
    let mut end = url.len();
    while end > 0 {
        let slice = &url[..end];
        let Some(last) = slice.chars().next_back() else {
            break;
        };
        let strip = match last {
            '.' | ',' | ';' | ':' | '!' | '?' | '\'' | '"' | '>' => true,
            ')' => {
                let open = slice.chars().filter(|&c| c == '(').count();
                let close = slice.chars().filter(|&c| c == ')').count();
                close > open
            }
            ']' => {
                let open = slice.chars().filter(|&c| c == '[').count();
                let close = slice.chars().filter(|&c| c == ']').count();
                close > open
            }
            _ => false,
        };
        if strip {
            end -= last.len_utf8();
        } else {
            break;
        }
    }
    &url[..end]
}
