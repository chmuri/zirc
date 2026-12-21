//! Pure, deterministic channel export formatters (TXT, JSON, Markdown).
//!
//! These functions operate solely on [`ChatMessageView`] values and never
//! touch the filesystem, network, or configuration. Exports contain only chat
//! content rendered from already-sanitized spans — never server passwords,
//! SASL secrets, or channel keys.

use std::fmt::Write as _;

use irc_format::TextSpan;

use crate::{ChatMessageView, MessageKind};

/// Output format selected for a channel export.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ExportFormat {
    /// Plain-text log lines (RFC 3339 UTC timestamps).
    Txt,
    /// Structured JSON document with message metadata and spans.
    Json,
    /// Markdown transcript with channel heading and escaped content.
    Markdown,
}

impl ExportFormat {
    /// Canonical lowercase identifier used in config and IPC frames.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Txt => "txt",
            Self::Json => "json",
            Self::Markdown => "markdown",
        }
    }

    /// File extension (without leading dot) for exported files.
    #[must_use]
    pub const fn extension(self) -> &'static str {
        match self {
            Self::Txt => "txt",
            Self::Json => "json",
            Self::Markdown => "md",
        }
    }

    /// Parses the canonical identifier (also accepts the `md` alias).
    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "txt" | "text" => Some(Self::Txt),
            "json" => Some(Self::Json),
            "markdown" | "md" => Some(Self::Markdown),
            _ => None,
        }
    }
}

fn civil_from_days(z: i64) -> (i32, u8, u8) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = y + i64::from(m <= 2);
    (year as i32, m as u8, d as u8)
}

fn timestamp_parts(timestamp_ms: u64) -> (i32, u8, u8, u8, u8, u8) {
    let secs = timestamp_ms / 1_000;
    let days = (secs / 86_400) as i64;
    let secs_of_day = secs % 86_400;
    let hour = (secs_of_day / 3_600) as u8;
    let minute = ((secs_of_day % 3_600) / 60) as u8;
    let second = (secs_of_day % 60) as u8;
    let (year, month, day) = civil_from_days(days);
    (year, month, day, hour, minute, second)
}

/// Formats a millisecond timestamp as RFC 3339 UTC (`YYYY-MM-DDTHH:MM:SSZ`).
#[must_use]
pub fn format_rfc3339_utc_ms(timestamp_ms: u64) -> String {
    let (year, month, day, hour, minute, second) = timestamp_parts(timestamp_ms);
    format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}Z")
}

/// Formats a millisecond timestamp as `HH:MM` in UTC.
#[must_use]
pub fn format_hhmm_utc_ms(timestamp_ms: u64) -> String {
    let (_, _, _, hour, minute, _) = timestamp_parts(timestamp_ms);
    format!("{hour:02}:{minute:02}")
}

/// Concatenates the plain text of all semantic spans.
#[must_use]
pub fn plain_text(spans: &[TextSpan]) -> String {
    let mut out = String::new();
    for span in spans {
        out.push_str(&span.text);
    }
    out
}

fn single_line(input: &str) -> String {
    input
        .chars()
        .map(|ch| match ch {
            '\r' | '\n' => ' ',
            _ => ch,
        })
        .collect()
}

fn kind_label(kind: MessageKind) -> &'static str {
    match kind {
        MessageKind::Chat => "chat",
        MessageKind::Action => "action",
        MessageKind::Notice => "notice",
        MessageKind::System => "system",
    }
}

/// Formats a single plain-text log/export line.
///
/// The line starts with an RFC 3339 UTC timestamp, never contains ANSI escape
/// sequences, and replaces embedded line breaks with spaces.
#[must_use]
pub fn format_log_line(timestamp_ms: u64, sender: &str, kind: MessageKind, text: &str) -> String {
    let timestamp = format_rfc3339_utc_ms(timestamp_ms);
    let sender = single_line(sender);
    let text = single_line(text);
    match kind {
        MessageKind::Chat => format!("{timestamp} <{sender}> {text}"),
        MessageKind::Action => format!("{timestamp} * {sender} {text}"),
        MessageKind::Notice => format!("{timestamp} -{sender}- {text}"),
        MessageKind::System => format!("{timestamp} *** {sender}: {text}"),
    }
}

/// Exports messages as plain-text lines (one message per line, RFC 3339 UTC).
#[must_use]
pub fn export_txt(messages: &[ChatMessageView]) -> String {
    let mut out = String::new();
    for message in messages {
        let text = plain_text(&message.spans);
        let line = format_log_line(message.timestamp_ms, &message.sender, message.kind, &text);
        out.push_str(&line);
        out.push('\n');
    }
    out
}

fn push_json_string(out: &mut String, input: &str) {
    out.push('"');
    for ch in input.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\u{08}' => out.push_str("\\b"),
            '\u{0C}' => out.push_str("\\f"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{2028}' => out.push_str("\\u2028"),
            '\u{2029}' => out.push_str("\\u2029"),
            c if (c as u32) < 0x20 => {
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            c => out.push(c),
        }
    }
    out.push('"');
}

/// Escapes `input` as a JSON string literal (including surrounding quotes).
///
/// Escapes `"`, `\`, ASCII control characters (`0x00..=0x1F`), and the JS line
/// separators `U+2028` / `U+2029`.
#[must_use]
pub fn escape_json_string(input: &str) -> String {
    let mut out = String::with_capacity(input.len() + 2);
    push_json_string(&mut out, input);
    out
}

fn span_kind_label(kind: irc_format::SpanKind) -> &'static str {
    match kind {
        irc_format::SpanKind::Text => "text",
        irc_format::SpanKind::Url => "url",
        irc_format::SpanKind::Channel => "channel",
        irc_format::SpanKind::Mention => "mention",
        irc_format::SpanKind::Emoji => "emoji",
        irc_format::SpanKind::CustomEmoji => "customEmoji",
        irc_format::SpanKind::Code => "code",
    }
}

fn push_span(out: &mut String, span: &TextSpan) {
    out.push_str("{\"kind\":\"");
    out.push_str(span_kind_label(span.kind));
    out.push_str("\",\"text\":");
    push_json_string(out, &span.text);
    let style = &span.style;
    let _ = write!(
        out,
        ",\"bold\":{},\"italic\":{},\"underline\":{},\"strikethrough\":{},\"monospace\":{}",
        style.bold, style.italic, style.underline, style.strikethrough, style.monospace
    );
    out.push_str(",\"fg\":");
    match style.fg {
        Some(rgb) => {
            let _ = write!(out, "\"#{:02x}{:02x}{:02x}\"", rgb.r, rgb.g, rgb.b);
        }
        None => out.push_str("null"),
    }
    out.push_str(",\"bg\":");
    match style.bg {
        Some(rgb) => {
            let _ = write!(out, "\"#{:02x}{:02x}{:02x}\"", rgb.r, rgb.g, rgb.b);
        }
        None => out.push_str("null"),
    }
    out.push('}');
}

/// Exports messages as a JSON document (`{"version":1,...,"messages":[...]}`).
///
/// The output is valid UTF-8 JSON containing only chat metadata, rendered
/// plain text, and semantic spans. Secrets and channel keys are never included.
#[must_use]
pub fn export_json(messages: &[ChatMessageView]) -> String {
    let mut out = String::with_capacity(64 + messages.len() * 256);
    out.push_str("{\"version\":1,\"format\":\"zirc-export\",\"message_count\":");
    let _ = write!(out, "{},\"messages\":[", messages.len());
    for (idx, message) in messages.iter().enumerate() {
        if idx > 0 {
            out.push(',');
        }
        let _ = write!(out, "{{\"id\":{},\"server_msgid\":", message.id.0);
        match &message.server_msgid {
            Some(value) => push_json_string(&mut out, value),
            None => out.push_str("null"),
        }
        let _ = write!(
            out,
            ",\"timestamp_ms\":{},\"timestamp\":",
            message.timestamp_ms
        );
        push_json_string(&mut out, &format_rfc3339_utc_ms(message.timestamp_ms));
        out.push_str(",\"sender\":");
        push_json_string(&mut out, &message.sender);
        out.push_str(",\"sender_key\":");
        push_json_string(&mut out, message.sender_key.as_str());
        let _ = write!(
            out,
            ",\"kind\":\"{}\",\"reply_to\":",
            kind_label(message.kind)
        );
        match &message.reply_to {
            Some(value) => push_json_string(&mut out, value),
            None => out.push_str("null"),
        }
        out.push_str(",\"text\":");
        push_json_string(&mut out, &plain_text(&message.spans));
        out.push_str(",\"spans\":[");
        for (span_idx, span) in message.spans.iter().enumerate() {
            if span_idx > 0 {
                out.push(',');
            }
            push_span(&mut out, span);
        }
        out.push_str("]}");
    }
    out.push_str("]}");
    out
}

/// Escapes Markdown control characters so user content cannot inject markup
/// or raw HTML into the exported transcript.
#[must_use]
pub fn escape_markdown(input: &str) -> String {
    let mut out = String::with_capacity(input.len() + 8);
    for ch in input.chars() {
        if matches!(
            ch,
            '\\' | '*' | '_' | '`' | '[' | ']' | '#' | '<' | '>' | '~' | '|'
        ) {
            out.push('\\');
        }
        out.push(ch);
    }
    out
}

fn render_markdown_spans(spans: &[TextSpan]) -> String {
    let mut out = String::new();
    for span in spans {
        if span.text.is_empty() {
            continue;
        }
        let mut piece = if span.style.monospace {
            let sanitized = span.text.replace('`', "'");
            format!("`{sanitized}`")
        } else {
            escape_markdown(&span.text)
        };
        if span.style.bold {
            piece = format!("**{piece}**");
        }
        if span.style.italic {
            piece = format!("*{piece}*");
        }
        if span.style.strikethrough {
            piece = format!("~~{piece}~~");
        }
        out.push_str(&piece);
    }
    out
}

/// Exports messages as a Markdown transcript.
///
/// The transcript begins with a channel heading (`# <channel>`) when a channel
/// name is supplied, otherwise `# Chat export`. Each message is rendered as
/// `**nick** HH:MM: text` (UTC); `/me` actions are wrapped in italics. All
/// user-controlled text is escaped so no raw HTML or accidental Markdown
/// formatting leaks into the document. Colors are intentionally omitted.
#[must_use]
pub fn export_markdown(messages: &[ChatMessageView], channel_name: Option<&str>) -> String {
    let heading = match channel_name.map(str::trim).filter(|name| !name.is_empty()) {
        Some(name) => escape_markdown(name),
        None => "Chat export".to_owned(),
    };
    let mut out = String::with_capacity(32 + messages.len() * 64);
    let _ = writeln!(out, "# {heading}");
    out.push('\n');
    for message in messages {
        let sender = escape_markdown(&message.sender);
        let time = format_hhmm_utc_ms(message.timestamp_ms);
        let mut body = render_markdown_spans(&message.spans);
        body = single_line(&body);
        if message.kind == MessageKind::Action {
            body = format!("*{body}*");
        }
        let _ = writeln!(out, "**{sender}** {time}: {body}");
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{CaseMapping, MsgId, NickKey};
    use irc_format::{Rgb, SpanKind, TextStyle};

    fn msg(id: u64, ts_ms: u64, sender: &str, kind: MessageKind, text: &str) -> ChatMessageView {
        ChatMessageView {
            id: MsgId(id),
            server_msgid: None,
            timestamp_ms: ts_ms,
            sender: sender.to_owned(),
            sender_key: NickKey::normalize(sender, CaseMapping::Rfc1459),
            sender_prefix: None,
            coalesced: false,
            kind,
            system_event: None,
            system_detail: None,
            spans: vec![TextSpan {
                kind: SpanKind::Text,
                text: text.to_owned(),
                style: TextStyle::default(),
            }],
            reply_to: None,
            avatar_data_uri: None,
            nick_color_hex: None,
            delivery: None,
        }
    }

    #[test]
    fn export_format_parses_canonical_and_alias_tokens() {
        assert_eq!(ExportFormat::parse("txt"), Some(ExportFormat::Txt));
        assert_eq!(ExportFormat::parse("JSON"), Some(ExportFormat::Json));
        assert_eq!(
            ExportFormat::parse("markdown"),
            Some(ExportFormat::Markdown)
        );
        assert_eq!(ExportFormat::parse("md"), Some(ExportFormat::Markdown));
        assert_eq!(ExportFormat::parse("pdf"), None);
        assert_eq!(ExportFormat::Txt.as_str(), "txt");
        assert_eq!(ExportFormat::Markdown.extension(), "md");
    }

    #[test]
    fn format_log_line_uses_utc_rfc3339_and_kind_markers() {
        let ts = 1_709_164_800_000; // 2024-02-29T00:00:00Z
        assert_eq!(
            format_log_line(ts, "Alice", MessageKind::Chat, "hello\nworld"),
            "2024-02-29T00:00:00Z <Alice> hello world"
        );
        assert_eq!(
            format_log_line(ts, "Alice", MessageKind::Action, "waves"),
            "2024-02-29T00:00:00Z * Alice waves"
        );
        assert_eq!(
            format_log_line(ts, "Server", MessageKind::Notice, "motd"),
            "2024-02-29T00:00:00Z -Server- motd"
        );
    }

    #[test]
    fn export_txt_handles_empty_utf8_emoji_and_rtl() {
        assert_eq!(export_txt(&[]), "");
        let messages = vec![
            msg(1, 1_709_164_800_000, "Alice", MessageKind::Chat, "hello 👋"),
            msg(
                2,
                1_709_164_860_000,
                "Bob",
                MessageKind::Action,
                "مرحبا שלום",
            ),
        ];
        let txt = export_txt(&messages);
        assert!(txt.contains("2024-02-29T00:00:00Z <Alice> hello 👋\n"));
        assert!(txt.contains("2024-02-29T00:01:00Z * Bob مرحبا שלום\n"));
        assert_eq!(txt.lines().count(), 2);
    }

    #[test]
    fn export_json_escapes_quotes_control_and_unicode_separators() {
        let mut message = msg(
            7,
            1_709_164_800_000,
            "Alice",
            MessageKind::Chat,
            "quote \" slash \\ line\nbreak\u{0001}\u{2028}\u{2029}",
        );
        message.server_msgid = Some("srv-7".to_owned());
        message.reply_to = Some("parent-1".to_owned());
        message.spans[0].style.bold = true;
        message.spans[0].style.fg = Some(Rgb::new(0x7a, 0xa8, 0xff));
        let json = export_json(&[message]);
        assert!(json.starts_with("{\"version\":1,\"format\":\"zirc-export\",\"message_count\":1"));
        assert!(json.contains("\"id\":7"));
        assert!(json.contains("\"server_msgid\":\"srv-7\""));
        assert!(json.contains("\"reply_to\":\"parent-1\""));
        assert!(json.contains("\"kind\":\"chat\""));
        assert!(json.contains("\"timestamp\":\"2024-02-29T00:00:00Z\""));
        assert!(json.contains("quote \\\" slash \\\\ line\\nbreak\\u0001\\u2028\\u2029"));
        assert!(json.contains("\"bold\":true"));
        assert!(json.contains("\"fg\":\"#7aa8ff\""));
        assert!(json.contains("\"bg\":null"));
        assert!(!json.contains('\n'));
        assert!(!json.contains('\u{2028}'));
        assert!(!json.contains('\u{2029}'));
    }

    #[test]
    fn export_json_handles_empty_input_and_nulls() {
        let empty = export_json(&[]);
        assert_eq!(
            empty,
            "{\"version\":1,\"format\":\"zirc-export\",\"message_count\":0,\"messages\":[]}"
        );
        let message = msg(1, 0, "Alice", MessageKind::Notice, "");
        let json = export_json(&[message]);
        assert!(json.contains("\"server_msgid\":null"));
        assert!(json.contains("\"reply_to\":null"));
        assert!(json.contains("\"text\":\"\""));
        assert!(json.contains("\"kind\":\"notice\""));
    }

    #[test]
    fn export_markdown_escapes_specials_and_formats_action() {
        assert_eq!(
            escape_markdown("*bold* _it_ #tag [x](y) `code` <b>"),
            "\\*bold\\* \\_it\\_ \\#tag \\[x\\](y) \\`code\\` \\<b\\>"
        );
        let messages = vec![
            msg(
                1,
                1_709_164_800_000,
                "Alice*",
                MessageKind::Chat,
                "see **this** [link] `x` #tag",
            ),
            msg(
                2,
                1_709_164_860_000,
                "Bob",
                MessageKind::Action,
                "waves *hi*",
            ),
        ];
        let md = export_markdown(&messages, Some("#rust_[pl]"));
        assert!(md.starts_with("# \\#rust\\_\\[pl\\]\n\n"));
        assert!(
            md.contains("**Alice\\*** 00:00: see \\*\\*this\\*\\* \\[link\\] \\`x\\` \\#tag\n")
        );
        assert!(md.contains("**Bob** 00:01: *waves \\*hi\\**\n"));
        assert!(!md.contains("<script"));
    }

    #[test]
    fn export_markdown_renders_bold_italic_spans_and_default_header() {
        let mut message = msg(1, 1_709_164_800_000, "Alice", MessageKind::Chat, "x");
        message.spans = vec![
            TextSpan {
                kind: SpanKind::Text,
                text: "bold".to_owned(),
                style: TextStyle {
                    bold: true,
                    ..TextStyle::default()
                },
            },
            TextSpan {
                kind: SpanKind::Text,
                text: " italic".to_owned(),
                style: TextStyle {
                    italic: true,
                    ..TextStyle::default()
                },
            },
        ];
        let md = export_markdown(&[message], None);
        assert!(md.starts_with("# Chat export\n\n"));
        assert!(md.contains("**Alice** 00:00: **bold*** italic*\n"));
    }
}
