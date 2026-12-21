//! Pure-`std` JSON serialization and bounded validation codec for `irc-ui` IPC.
//!
//! Avoids `serde`/`serde_json` per `docs/adr/0002-zero-bloat-policy.md`.

use std::collections::BTreeMap;
use std::fmt::{self, Write as _};

use irc_core::{
    AdvancedPatch, AppearancePatch, CapTogglePatch, ChannelId, ChannelListEntry, ChatMessageView,
    Command, ConfigPatch, ConnectionState, DisconnectReason, Event, EventBatch, ExportFormat,
    GeneralPatch, HistoryOverridePatch, HistoryPatch, MemberView, MessageKind, MessagesPatch,
    MsgId, NoticeSeverity, NotificationsPatch, PrivacyPatch, RawLogDirection, RawLogEntry,
    SearchHit, SearchScope, ServerId, ServerPatch, ShortcutsPatch, SuggestedAction, TypingState,
    UiServerProfile, UiSettingsView, UiStatePatch, UiStateSnapshot,
};
use irc_format::{Rgb, SpanKind, TextSpan, sanitize_external_url};

/// Hard upper bound for incoming JSON command frames (64 KiB).
pub const MAX_JSON_BYTES: usize = 65_536;

/// Hard upper bound for JSON nesting depth in incoming frames.
pub const MAX_JSON_DEPTH: usize = 16;

/// Hard upper bound for any outgoing encoded event frame (256 KiB).
pub const MAX_ENCODED_FRAME_BYTES: usize = 256 * 1024;

/// Maximum chat messages carried by a single outgoing messages/history frame.
pub const MAX_MESSAGES_PER_FRAME: usize = 50;

/// Maximum member entries (`added` + `updated` + `removed`) per members frame.
pub const MAX_MEMBERS_PER_FRAME: usize = 256;

/// Maximum search hits carried by a single outgoing search results frame.
pub const MAX_HITS_PER_FRAME: usize = 200;

/// Maximum channel list entries carried by a single outgoing `channel_list_results` frame.
pub const MAX_CHANNEL_LIST_PER_FRAME: usize = 200;

/// Maximum raw log entries carried by a single outgoing `raw_log_lines` frame.
pub const MAX_RAW_LOG_PER_FRAME: usize = 100;

/// Effective outgoing frame budget. Kept at 64 KiB (stricter than the 256 KiB
/// hard cap) so every emitted frame also passes [`validate_json_frame`] and
/// stays comfortably within WebView `evaluate_script` limits.
const FRAME_BUDGET: usize = MAX_JSON_BYTES;

/// Reserve for the `{"events":[...]}` wrapper around a single event frame.
const FRAME_WRAPPER_BYTES: usize = 16;

/// Maximum serialized size of one event object inside an outgoing frame.
const EVENT_BUDGET: usize = FRAME_BUDGET - FRAME_WRAPPER_BYTES;

/// Reserve for event headers/footers (`type`, ids, counts, deltas, flags).
const EVENT_HEADER_RESERVE: usize = 512;

/// Maximum serialized payload bytes (message objects, members, hits, spans).
const EVENT_PAYLOAD_BUDGET: usize = EVENT_BUDGET - EVENT_HEADER_RESERVE;

/// Errors returned by [`validate_json_frame`] or decoding helpers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum JsonCodecError {
    /// Input exceeded [`MAX_JSON_BYTES`].
    InputTooLarge {
        /// Actual byte length.
        actual: usize,
        /// Maximum allowed byte length.
        limit: usize,
    },
    /// Nesting depth exceeded [`MAX_JSON_DEPTH`].
    DepthExceeded {
        /// Maximum allowed depth.
        limit: usize,
    },
    /// Malformed JSON syntax.
    InvalidSyntax(String),
    /// Command type is not supported by the decoder.
    UnsupportedCommand(String),
    /// Command is purely presentational and intentionally maps to no engine command.
    IgnoredCommand(String),
    /// A required field is missing or has an invalid type/value.
    InvalidField(String),
}

impl fmt::Display for JsonCodecError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InputTooLarge { actual, limit } => {
                write!(f, "JSON frame too large: {actual} bytes (max {limit})")
            }
            Self::DepthExceeded { limit } => {
                write!(f, "JSON nesting depth exceeded maximum of {limit}")
            }
            Self::InvalidSyntax(msg) => write!(f, "invalid JSON syntax: {msg}"),
            Self::UnsupportedCommand(name) => write!(f, "unsupported command type '{name}'"),
            Self::IgnoredCommand(name) => {
                write!(f, "command '{name}' is handled in the UI only")
            }
            Self::InvalidField(msg) => write!(f, "invalid command field: {msg}"),
        }
    }
}

impl std::error::Error for JsonCodecError {}

/// Escapes a string as a JSON string literal (including surrounding quotes).
///
/// Escapes `\"`, `\\`, ASCII control characters (`0x00..=0x1F`), and JS line
/// separators `U+2028` / `U+2029`.
#[must_use]
pub fn escape_json_string(input: &str) -> String {
    let mut out = String::with_capacity(input.len() + 2);
    push_json_string(&mut out, input);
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

fn push_disconnect_reason(out: &mut String, reason: &DisconnectReason) {
    match reason {
        DisconnectReason::UserRequested => out.push_str("{\"type\":\"user_requested\"}"),
        DisconnectReason::NetworkError(msg) => {
            out.push_str("{\"type\":\"network_error\",\"message\":");
            push_json_string(out, msg);
            out.push('}');
        }
        DisconnectReason::TlsError(msg) => {
            out.push_str("{\"type\":\"tls_error\",\"message\":");
            push_json_string(out, msg);
            out.push('}');
        }
        DisconnectReason::SaslFailed => out.push_str("{\"type\":\"sasl_failed\"}"),
        DisconnectReason::PingTimeout => out.push_str("{\"type\":\"ping_timeout\"}"),
        DisconnectReason::ServerClosed(msg) => {
            out.push_str("{\"type\":\"server_closed\",\"message\":");
            push_json_string(out, msg);
            out.push('}');
        }
    }
}

fn push_connection_state(out: &mut String, state: &ConnectionState) {
    match state {
        ConnectionState::Disconnected { reason } => {
            out.push_str("{\"state\":\"disconnected\",\"reason\":");
            if let Some(r) = reason {
                push_disconnect_reason(out, r);
            } else {
                out.push_str("null");
            }
            out.push('}');
        }
        ConnectionState::Connecting {
            attempt,
            tls_enabled,
        } => {
            let _ = write!(
                out,
                "{{\"state\":\"connecting\",\"attempt\":{attempt},\"tls_enabled\":{tls_enabled}}}"
            );
        }
        ConnectionState::Negotiating {
            cap_ls_done,
            sasl_in_progress,
        } => {
            let _ = write!(
                out,
                "{{\"state\":\"negotiating\",\"cap_ls_done\":{cap_ls_done},\"sasl_in_progress\":{sasl_in_progress}}}"
            );
        }
        ConnectionState::Registered { current_nick, .. } => {
            out.push_str("{\"state\":\"registered\",\"current_nick\":");
            push_json_string(out, current_nick);
            out.push('}');
        }
        ConnectionState::Reconnecting {
            attempt,
            next_retry_ms,
            last_error,
        } => {
            let _ = write!(
                out,
                "{{\"state\":\"reconnecting\",\"attempt\":{attempt},\"next_retry_ms\":{next_retry_ms},\"last_error\":"
            );
            push_disconnect_reason(out, last_error);
            out.push('}');
        }
    }
}

fn message_kind_str(kind: MessageKind) -> &'static str {
    match kind {
        MessageKind::Chat => "chat",
        MessageKind::Action => "action",
        MessageKind::Notice => "notice",
        MessageKind::System => "system",
    }
}

fn system_event_str(event: irc_core::SystemEventKind) -> &'static str {
    event.as_str()
}

fn span_kind_str(kind: SpanKind) -> &'static str {
    match kind {
        SpanKind::Text => "text",
        SpanKind::Url => "url",
        SpanKind::Channel => "channel",
        SpanKind::Mention => "mention",
        SpanKind::Emoji => "emoji",
        SpanKind::CustomEmoji => "customEmoji",
        SpanKind::Code => "code",
    }
}

fn is_safe_avatar_uri(uri: &str) -> bool {
    uri.starts_with("data:image/svg+xml;") && !uri.chars().any(char::is_control)
}

fn is_hex_color(value: &str) -> bool {
    let bytes = value.as_bytes();
    bytes.len() == 7 && bytes[0] == b'#' && bytes[1..].iter().all(u8::is_ascii_hexdigit)
}

fn push_rgb(out: &mut String, rgb: Rgb) {
    let _ = write!(out, "\"#{:02x}{:02x}{:02x}\"", rgb.r, rgb.g, rgb.b);
}

fn push_span(out: &mut String, span: &TextSpan) {
    out.push_str("{\"kind\":\"");
    out.push_str(span_kind_str(span.kind));
    out.push_str("\",\"text\":");
    push_json_string(out, &span.text);
    if span.kind == SpanKind::Url {
        if let Some(safe_url) = sanitize_external_url(&span.text) {
            out.push_str(",\"url\":");
            push_json_string(out, safe_url);
        }
    }
    let style = &span.style;
    let _ = write!(
        out,
        ",\"bold\":{},\"italic\":{},\"underline\":{},\"strikethrough\":{},\"monospace\":{}",
        style.bold, style.italic, style.underline, style.strikethrough, style.monospace
    );
    if let Some(fg) = style.fg {
        out.push_str(",\"fg\":");
        push_rgb(out, fg);
    }
    if let Some(bg) = style.bg {
        out.push_str(",\"bg\":");
        push_rgb(out, bg);
    }
    out.push('}');
}

fn span_json(span: &TextSpan) -> String {
    let mut out = String::with_capacity(span.text.len() + 128);
    push_span(&mut out, span);
    out
}

fn span_with_text(span: &TextSpan, text: String) -> TextSpan {
    TextSpan {
        kind: span.kind,
        text,
        style: span.style,
    }
}

/// Byte length of `ch` contributed to a JSON string literal (without quotes).
fn json_escaped_char_len(ch: char) -> usize {
    match ch {
        '"' | '\\' | '\u{08}' | '\u{0C}' | '\n' | '\r' | '\t' => 2,
        '\u{2028}' | '\u{2029}' => 6,
        c if (c as u32) < 0x20 => 6,
        c => c.len_utf8(),
    }
}

/// Splits a single span into JSON span objects each at most `budget` bytes.
fn split_span_json(span: &TextSpan, budget: usize) -> Vec<String> {
    let full = span_json(span);
    if full.len() <= budget {
        return vec![full];
    }

    let empty = span_with_text(span, String::new());
    let overhead = span_json(&empty).len();
    let available = budget.saturating_sub(overhead).max(1);

    let mut pieces = Vec::new();
    let mut current = String::new();
    let mut current_len = 0usize;
    for ch in span.text.chars() {
        let char_len = json_escaped_char_len(ch);
        if !current.is_empty() && current_len + char_len > available {
            pieces.push(span_json(&span_with_text(
                span,
                std::mem::take(&mut current),
            )));
            current_len = 0;
        }
        current.push(ch);
        current_len += char_len;
    }
    if !current.is_empty() || pieces.is_empty() {
        pieces.push(span_json(&span_with_text(span, current)));
    }
    pieces
}

fn push_message_header(out: &mut String, msg: &ChatMessageView) {
    let _ = write!(out, "{{\"id\":{},\"server_msgid\":", msg.id.0);
    if let Some(server_msgid) = &msg.server_msgid {
        push_json_string(out, server_msgid);
    } else {
        out.push_str("null");
    }
    let _ = write!(out, ",\"timestamp_ms\":{},\"sender\":", msg.timestamp_ms);
    push_json_string(out, &msg.sender);
    out.push_str(",\"sender_key\":");
    push_json_string(out, msg.sender_key.as_str());
    let _ = write!(
        out,
        ",\"coalesced\":{},\"kind\":\"{}\",\"system_event\":",
        msg.coalesced,
        message_kind_str(msg.kind)
    );
    match msg.system_event {
        Some(event) => {
            out.push('"');
            out.push_str(system_event_str(event));
            out.push('"');
        }
        None => out.push_str("null"),
    }
    out.push_str(",\"system_detail\":");
    match msg.system_detail.as_deref() {
        Some(detail) => push_json_string(out, detail),
        None => out.push_str("null"),
    }
    out.push_str(",\"reply_to\":");
    if let Some(reply_to) = &msg.reply_to {
        push_json_string(out, reply_to);
    } else {
        out.push_str("null");
    }
    out.push_str(",\"avatar_data_uri\":");
    match msg.avatar_data_uri.as_deref() {
        Some(uri) if is_safe_avatar_uri(uri) => push_json_string(out, uri),
        _ => out.push_str("null"),
    }
    out.push_str(",\"nick_color\":");
    match msg.nick_color_hex.as_deref() {
        Some(hex) if is_hex_color(hex) => push_json_string(out, hex),
        _ => out.push_str("null"),
    }
    out.push_str(",\"sender_prefix\":");
    match msg.sender_prefix {
        Some(prefix) if matches!(prefix, '~' | '&' | '@' | '%' | '+') => {
            let mut buf = [0u8; 4];
            push_json_string(out, prefix.encode_utf8(&mut buf));
        }
        _ => out.push_str("null"),
    }
    out.push_str(",\"delivery\":");
    match msg.delivery {
        Some(delivery) => {
            out.push('"');
            out.push_str(delivery.as_str());
            out.push('"');
        }
        None => out.push_str("null"),
    }
    out.push_str(",\"spans\":[");
}

fn message_json(msg: &ChatMessageView) -> String {
    let mut out = String::with_capacity(256);
    push_message_header(&mut out, msg);
    for (idx, span) in msg.spans.iter().enumerate() {
        if idx > 0 {
            out.push(',');
        }
        push_span(&mut out, span);
    }
    out.push_str("]}");
    out
}

/// Serializes a message into one or more bounded message JSON objects.
///
/// Oversized span lists are split across continuation message objects sharing
/// the same metadata; a single oversized span is split at UTF-8 boundaries.
fn message_fragments(msg: &ChatMessageView, max_bytes: usize) -> Vec<String> {
    let full = message_json(msg);
    if full.len() <= max_bytes {
        return vec![full];
    }

    let mut header = String::with_capacity(256);
    push_message_header(&mut header, msg);
    let fixed = header.len() + 2;
    if fixed >= max_bytes {
        return vec![full];
    }
    let available = max_bytes - fixed;

    let mut span_pieces: Vec<String> = Vec::new();
    for span in &msg.spans {
        let single = span_json(span);
        if single.len() <= available {
            span_pieces.push(single);
        } else {
            span_pieces.extend(split_span_json(span, available));
        }
    }

    if span_pieces.is_empty() {
        let mut out = header;
        out.push_str("]}");
        return vec![out];
    }

    let mut fragments = Vec::new();
    let mut current = String::new();
    for piece in span_pieces {
        if !current.is_empty() && current.len() + 1 + piece.len() > available {
            let mut out = String::with_capacity(header.len() + current.len() + 2);
            out.push_str(&header);
            out.push_str(&current);
            out.push_str("]}");
            fragments.push(out);
            current.clear();
        }
        if !current.is_empty() {
            current.push(',');
        }
        current.push_str(&piece);
    }
    if !current.is_empty() {
        let mut out = String::with_capacity(header.len() + current.len() + 2);
        out.push_str(&header);
        out.push_str(&current);
        out.push_str("]}");
        fragments.push(out);
    }
    fragments
}

fn collect_message_fragments(messages: &[ChatMessageView]) -> Vec<String> {
    let mut fragments = Vec::with_capacity(messages.len());
    for msg in messages {
        fragments.extend(message_fragments(msg, EVENT_PAYLOAD_BUDGET));
    }
    fragments
}

fn push_messages_array(out: &mut String, messages: &[String]) {
    out.push_str(",\"messages\":[");
    for (idx, msg) in messages.iter().enumerate() {
        if idx > 0 {
            out.push(',');
        }
        out.push_str(msg);
    }
    out.push_str("]}");
}

fn build_messages_appended_event(
    server_id: u32,
    channel_id: u64,
    messages: &[String],
    include_deltas: bool,
    unread_delta: u32,
    mention_delta: u32,
) -> String {
    let mut out = String::with_capacity(EVENT_BUDGET.min(1024 + messages.len() * 128));
    let _ = write!(
        out,
        "{{\"type\":\"messages_appended\",\"server_id\":{server_id},\"channel_id\":{channel_id},\"count\":{}",
        messages.len()
    );
    if include_deltas {
        let _ = write!(
            out,
            ",\"unread_delta\":{unread_delta},\"mention_delta\":{mention_delta}"
        );
    }
    push_messages_array(&mut out, messages);
    out
}

fn build_history_window_event(
    server_id: u32,
    channel_id: u64,
    messages: &[String],
    include_has_more: bool,
    has_more_before: bool,
    read_marker: Option<MsgId>,
) -> String {
    let mut out = String::with_capacity(EVENT_BUDGET.min(1024 + messages.len() * 128));
    let _ = write!(
        out,
        "{{\"type\":\"history_window_loaded\",\"server_id\":{server_id},\"channel_id\":{channel_id},\"count\":{}",
        messages.len()
    );
    if include_has_more {
        let _ = write!(out, ",\"has_more_before\":{has_more_before}");
    }
    match read_marker {
        Some(id) => {
            let _ = write!(out, ",\"read_marker\":{}", id.0);
        }
        None => out.push_str(",\"read_marker\":null"),
    }
    push_messages_array(&mut out, messages);
    out
}

fn chunk_message_fragments(fragments: &[String], max_per_frame: usize) -> Vec<(usize, usize)> {
    let mut ranges = Vec::new();
    let mut idx = 0usize;
    while idx < fragments.len() {
        let start = idx;
        let mut payload_len = 0usize;
        let mut count = 0usize;
        while idx < fragments.len() && count < max_per_frame {
            let extra = if count == 0 {
                fragments[idx].len()
            } else {
                fragments[idx].len() + 1
            };
            if count > 0 && payload_len + extra > EVENT_PAYLOAD_BUDGET {
                break;
            }
            payload_len += extra;
            count += 1;
            idx += 1;
        }
        ranges.push((start, idx));
    }
    ranges
}

fn encode_messages_appended(
    server_id: u32,
    channel_id: u64,
    messages: &[ChatMessageView],
    unread_delta: u32,
    mention_delta: u32,
) -> Vec<String> {
    let fragments = collect_message_fragments(messages);
    if fragments.is_empty() {
        return vec![build_messages_appended_event(
            server_id,
            channel_id,
            &fragments,
            true,
            unread_delta,
            mention_delta,
        )];
    }
    chunk_message_fragments(&fragments, MAX_MESSAGES_PER_FRAME)
        .into_iter()
        .enumerate()
        .map(|(chunk_idx, (start, end))| {
            build_messages_appended_event(
                server_id,
                channel_id,
                &fragments[start..end],
                chunk_idx == 0,
                unread_delta,
                mention_delta,
            )
        })
        .collect()
}

fn encode_history_window_loaded(
    server_id: u32,
    channel_id: u64,
    messages: &[ChatMessageView],
    has_more_before: bool,
    read_marker: Option<MsgId>,
) -> Vec<String> {
    let fragments = collect_message_fragments(messages);
    if fragments.is_empty() {
        return vec![build_history_window_event(
            server_id,
            channel_id,
            &fragments,
            true,
            has_more_before,
            read_marker,
        )];
    }
    let ranges = chunk_message_fragments(&fragments, MAX_MESSAGES_PER_FRAME);
    let last_chunk = ranges.len().saturating_sub(1);
    ranges
        .into_iter()
        .enumerate()
        .map(|(chunk_idx, (start, end))| {
            build_history_window_event(
                server_id,
                channel_id,
                &fragments[start..end],
                chunk_idx == last_chunk,
                has_more_before,
                read_marker,
            )
        })
        .collect()
}

fn build_thread_loaded_event(
    request_id: u64,
    server_id: u32,
    channel_id: u64,
    root_json: Option<&str>,
    replies: &[String],
) -> String {
    let mut out = String::with_capacity(EVENT_BUDGET.min(1024 + replies.len() * 128));
    let _ = write!(
        out,
        "{{\"type\":\"thread_loaded\",\"request_id\":{request_id},\"server_id\":{server_id},\"channel_id\":{channel_id},\"count\":{},\"root\":",
        replies.len()
    );
    match root_json {
        Some(root) => out.push_str(root),
        None => out.push_str("null"),
    }
    out.push_str(",\"replies\":[");
    for (idx, reply) in replies.iter().enumerate() {
        if idx > 0 {
            out.push(',');
        }
        out.push_str(reply);
    }
    out.push_str("]}");
    out
}

fn encode_thread_loaded(
    request_id: u64,
    server_id: u32,
    channel_id: u64,
    root: Option<&ChatMessageView>,
    replies: &[ChatMessageView],
) -> Vec<String> {
    let root_json = root.and_then(|view| {
        message_fragments(view, EVENT_PAYLOAD_BUDGET)
            .into_iter()
            .next()
    });
    let reply_fragments = collect_message_fragments(replies);
    let ranges = chunk_message_fragments(&reply_fragments, MAX_MESSAGES_PER_FRAME);
    if ranges.is_empty() {
        return vec![build_thread_loaded_event(
            request_id,
            server_id,
            channel_id,
            root_json.as_deref(),
            &[],
        )];
    }
    ranges
        .into_iter()
        .enumerate()
        .map(|(chunk_idx, (start, end))| {
            build_thread_loaded_event(
                request_id,
                server_id,
                channel_id,
                if chunk_idx == 0 {
                    root_json.as_deref()
                } else {
                    None
                },
                &reply_fragments[start..end],
            )
        })
        .collect()
}

fn encode_topic_changed(
    server_id: u32,
    channel_id: u64,
    topic_spans: &[TextSpan],
    set_by: Option<&str>,
) -> Vec<String> {
    let mut set_by_json = String::new();
    if let Some(nick) = set_by {
        push_json_string(&mut set_by_json, nick);
    } else {
        set_by_json.push_str("null");
    }
    let payload_budget = EVENT_BUDGET.saturating_sub(128 + set_by_json.len());

    let mut span_pieces = Vec::new();
    for span in topic_spans {
        let single = span_json(span);
        if single.len() <= payload_budget {
            span_pieces.push(single);
        } else {
            span_pieces.extend(split_span_json(span, payload_budget));
        }
    }

    let build_event = |pieces: &[String]| {
        let mut out = String::with_capacity(payload_budget.min(EVENT_BUDGET));
        let _ = write!(
            out,
            "{{\"type\":\"topic_changed\",\"server_id\":{server_id},\"channel_id\":{channel_id},\"topic_spans\":["
        );
        for (idx, piece) in pieces.iter().enumerate() {
            if idx > 0 {
                out.push(',');
            }
            out.push_str(piece);
        }
        out.push_str("],\"set_by\":");
        out.push_str(&set_by_json);
        out.push('}');
        out
    };

    if span_pieces.is_empty() {
        return vec![build_event(&[])];
    }

    let mut events = Vec::new();
    let mut start = 0usize;
    while start < span_pieces.len() {
        let mut end = start;
        let mut payload_len = 0usize;
        while end < span_pieces.len() {
            let extra = if end == start {
                span_pieces[end].len()
            } else {
                span_pieces[end].len() + 1
            };
            if end > start && payload_len + extra > payload_budget {
                break;
            }
            payload_len += extra;
            end += 1;
        }
        events.push(build_event(&span_pieces[start..end]));
        start = end;
    }
    events
}

fn member_json(member: &MemberView) -> String {
    let mut out = String::with_capacity(member.nick.len() + 64);
    out.push_str("{\"key\":");
    push_json_string(&mut out, member.key.as_str());
    out.push_str(",\"nick\":");
    push_json_string(&mut out, &member.nick);
    out.push_str(",\"highest_prefix\":");
    if let Some(prefix) = member.highest_prefix {
        let mut buf = [0u8; 4];
        push_json_string(&mut out, prefix.encode_utf8(&mut buf));
    } else {
        out.push_str("null");
    }
    let _ = write!(out, ",\"is_away\":{}}}", member.is_away);
    out
}

enum MemberItem {
    Added(String),
    Updated(String),
    Removed(String),
}

fn build_members_delta_event(
    server_id: u32,
    channel_id: u64,
    added: &[String],
    removed: &[String],
    updated: &[String],
) -> String {
    let mut out = String::with_capacity(256);
    let _ = write!(
        out,
        "{{\"type\":\"members_delta\",\"server_id\":{server_id},\"channel_id\":{channel_id}"
    );
    for (name, items) in [("added", added), ("updated", updated), ("removed", removed)] {
        out.push_str(",\"");
        out.push_str(name);
        out.push_str("\":[");
        for (idx, item) in items.iter().enumerate() {
            if idx > 0 {
                out.push(',');
            }
            out.push_str(item);
        }
        out.push(']');
    }
    out.push('}');
    out
}

fn encode_members_delta(
    server_id: u32,
    channel_id: u64,
    added: &[MemberView],
    removed: &[&str],
    updated: &[MemberView],
) -> Vec<String> {
    let mut items = Vec::with_capacity(added.len() + removed.len() + updated.len());
    for member in added {
        items.push(MemberItem::Added(member_json(member)));
    }
    for member in updated {
        items.push(MemberItem::Updated(member_json(member)));
    }
    for key in removed {
        let mut key_json = String::with_capacity(key.len() + 2);
        push_json_string(&mut key_json, key);
        items.push(MemberItem::Removed(key_json));
    }

    let mut events = Vec::new();
    let mut added_buf: Vec<String> = Vec::new();
    let mut updated_buf: Vec<String> = Vec::new();
    let mut removed_buf: Vec<String> = Vec::new();
    let mut total = 0usize;
    let mut payload_len = 0usize;

    let flush = |events: &mut Vec<String>,
                 added_buf: &mut Vec<String>,
                 updated_buf: &mut Vec<String>,
                 removed_buf: &mut Vec<String>,
                 total: &mut usize,
                 payload_len: &mut usize| {
        events.push(build_members_delta_event(
            server_id,
            channel_id,
            added_buf,
            removed_buf,
            updated_buf,
        ));
        added_buf.clear();
        updated_buf.clear();
        removed_buf.clear();
        *total = 0;
        *payload_len = 0;
    };

    for item in items {
        let json = match &item {
            MemberItem::Added(s) | MemberItem::Updated(s) | MemberItem::Removed(s) => s,
        };
        let extra = json.len() + 1;
        if total > 0
            && (total >= MAX_MEMBERS_PER_FRAME || payload_len + extra > EVENT_PAYLOAD_BUDGET)
        {
            flush(
                &mut events,
                &mut added_buf,
                &mut updated_buf,
                &mut removed_buf,
                &mut total,
                &mut payload_len,
            );
        }
        match item {
            MemberItem::Added(s) => added_buf.push(s),
            MemberItem::Updated(s) => updated_buf.push(s),
            MemberItem::Removed(s) => removed_buf.push(s),
        }
        total += 1;
        payload_len += extra;
    }
    if total > 0 || events.is_empty() {
        events.push(build_members_delta_event(
            server_id,
            channel_id,
            &added_buf,
            &removed_buf,
            &updated_buf,
        ));
    }
    events
}

fn search_hit_json(hit: &SearchHit) -> String {
    let mut out = String::with_capacity(hit.snippet.len() + 256);
    let _ = write!(
        out,
        "{{\"msg_id\":{},\"match_start\":{},\"match_end\":{},\"snippet_match_start\":{},\"snippet_match_end\":{},\"snippet\":",
        hit.msg_id.0,
        hit.match_start,
        hit.match_end,
        hit.snippet_match_start,
        hit.snippet_match_end
    );
    push_json_string(&mut out, &hit.snippet);
    out.push_str(",\"sender\":");
    push_json_string(&mut out, &hit.sender);
    let _ = write!(out, ",\"timestamp_ms\":{}", hit.timestamp_ms);
    out.push_str(",\"server_id\":");
    match hit.server_id {
        Some(id) => {
            let _ = write!(out, "{}", id.0);
        }
        None => out.push_str("null"),
    }
    out.push_str(",\"channel_id\":");
    match hit.channel_id {
        Some(id) => {
            let _ = write!(out, "{}", id.0);
        }
        None => out.push_str("null"),
    }
    out.push_str(",\"channel_name\":");
    match hit.channel_name.as_deref() {
        Some(name) => push_json_string(&mut out, name),
        None => out.push_str("null"),
    }
    out.push('}');
    out
}

fn encode_search_results(request_id: u64, hits: &[SearchHit]) -> Vec<String> {
    let items: Vec<String> = hits.iter().map(search_hit_json).collect();
    if items.is_empty() {
        return vec![format!(
            "{{\"type\":\"search_results\",\"request_id\":{request_id},\"hit_count\":0,\"hits\":[]}}"
        )];
    }
    let mut events = Vec::new();
    let mut start = 0usize;
    while start < items.len() {
        let mut end = start;
        let mut payload_len = 0usize;
        while end < items.len() && end - start < MAX_HITS_PER_FRAME {
            let extra = if end == start {
                items[end].len()
            } else {
                items[end].len() + 1
            };
            if end > start && payload_len + extra > EVENT_PAYLOAD_BUDGET {
                break;
            }
            payload_len += extra;
            end += 1;
        }
        let mut out = String::with_capacity(128 + payload_len);
        let _ = write!(
            out,
            "{{\"type\":\"search_results\",\"request_id\":{request_id},\"hit_count\":{},\"hits\":[",
            end - start
        );
        for (idx, hit) in items[start..end].iter().enumerate() {
            if idx > 0 {
                out.push(',');
            }
            out.push_str(hit);
        }
        out.push_str("]}");
        events.push(out);
        start = end;
    }
    events
}

fn quick_switch_item_json(item: &irc_core::QuickSwitchItem) -> String {
    let mut out = String::with_capacity(item.label.len() + item.server_name.len() + 96);
    let _ = write!(
        out,
        "{{\"server_id\":{},\"channel_id\":{},\"kind\":\"{}\",\"label\":",
        item.server_id.0,
        item.channel_id.0,
        item.kind.as_str()
    );
    push_json_string(&mut out, &item.label);
    out.push_str(",\"server_name\":");
    push_json_string(&mut out, &item.server_name);
    let _ = write!(out, ",\"score\":{}}}", item.score);
    out
}

fn encode_quick_switch_results(items: &[irc_core::QuickSwitchItem]) -> Vec<String> {
    let pieces: Vec<String> = items.iter().map(quick_switch_item_json).collect();
    if pieces.is_empty() {
        return vec!["{\"type\":\"quick_switch_results\",\"items\":[]}".to_owned()];
    }
    let mut events = Vec::new();
    let mut start = 0usize;
    while start < pieces.len() {
        let mut end = start;
        let mut payload_len = 0usize;
        while end < pieces.len() && end - start < MAX_MEMBERS_PER_FRAME {
            let extra = if end == start {
                pieces[end].len()
            } else {
                pieces[end].len() + 1
            };
            if end > start && payload_len + extra > EVENT_PAYLOAD_BUDGET {
                break;
            }
            payload_len += extra;
            end += 1;
        }
        let mut out = String::with_capacity(64 + payload_len);
        out.push_str("{\"type\":\"quick_switch_results\",\"items\":[");
        for (idx, item) in pieces[start..end].iter().enumerate() {
            if idx > 0 {
                out.push(',');
            }
            out.push_str(item);
        }
        out.push_str("]}");
        events.push(out);
        start = end;
    }
    events
}

fn push_ui_state_snapshot(out: &mut String, state: &UiStateSnapshot) {
    out.push_str("{\"type\":\"ui_state_snapshot\",\"window\":{");
    let _ = write!(
        out,
        "\"width\":{},\"height\":{},\"x\":",
        state.window.width, state.window.height
    );
    match state.window.x {
        Some(x) => {
            let _ = write!(out, "{x}");
        }
        None => out.push_str("null"),
    }
    out.push_str(",\"y\":");
    match state.window.y {
        Some(y) => {
            let _ = write!(out, "{y}");
        }
        None => out.push_str("null"),
    }
    out.push_str(",\"maximized\":");
    match state.window.maximized {
        Some(value) => {
            let _ = write!(out, "{value}");
        }
        None => out.push_str("null"),
    }
    out.push_str("},\"sidebar_width\":");
    push_opt_u32(out, state.sidebar_width);
    out.push_str(",\"context_width\":");
    push_opt_u32(out, state.context_width);
    out.push_str(",\"sidebar_collapsed\":");
    push_opt_bool(out, state.sidebar_collapsed);
    out.push_str(",\"context_collapsed\":");
    push_opt_bool(out, state.context_collapsed);
    out.push_str(",\"collapsed_sections\":");
    push_string_array(out, &state.collapsed_sections);
    out.push_str(",\"rail_order\":");
    push_string_array(out, &state.rail_order);
    out.push_str(",\"last_channel\":");
    match state.last_channel {
        Some((server_id, channel_id)) => {
            let _ = write!(
                out,
                "{{\"server_id\":{},\"channel_id\":{}}}",
                server_id.0, channel_id.0
            );
        }
        None => out.push_str("null"),
    }
    out.push_str(",\"drafts\":{");
    for (idx, (key, value)) in state.drafts.iter().enumerate() {
        if idx > 0 {
            out.push(',');
        }
        push_json_string(out, key);
        out.push(':');
        push_json_string(out, value);
    }
    out.push_str("},\"density\":");
    push_opt_json_string(out, state.density.as_deref());
    out.push_str(",\"theme\":");
    push_opt_json_string(out, state.theme.as_deref());
    out.push('}');
}

fn push_settings_snapshot(out: &mut String, settings: &UiSettingsView) {
    out.push_str("{\"type\":\"settings_snapshot\",\"general\":{\"language\":");
    push_json_string(out, &settings.general.language);
    let _ = write!(
        out,
        ",\"close_to_tray\":{},\"autostart\":{},\"confirm_close\":{},\"link_behavior\":",
        settings.general.close_to_tray, settings.general.autostart, settings.general.confirm_close
    );
    push_json_string(out, &settings.general.link_behavior);
    out.push_str("},\"appearance\":{\"theme\":");
    push_json_string(out, &settings.appearance.theme);
    out.push_str(",\"density\":");
    push_json_string(out, &settings.appearance.density);
    let scale = if settings.appearance.font_scale.is_finite() {
        settings.appearance.font_scale
    } else {
        1.0
    };
    let _ = write!(
        out,
        ",\"font_scale\":{scale},\"ui_font_size\":{},\"chat_font_size\":{},\"time_format\":",
        settings.appearance.ui_font_size, settings.appearance.chat_font_size
    );
    push_json_string(out, &settings.appearance.time_format);
    let _ = write!(
        out,
        ",\"nick_colors\":{},\"avatars\":{},\"panel_visibility\":",
        settings.appearance.nick_colors, settings.appearance.avatars
    );
    push_json_string(out, &settings.appearance.panel_visibility);
    out.push_str("},\"messages\":{\"highlights\":");
    push_string_array(out, &settings.messages.highlights);
    out.push_str(",\"system_events\":");
    push_json_string(out, &settings.messages.system_events);
    out.push_str(",\"enter_mode\":");
    push_json_string(out, &settings.messages.enter_mode);
    out.push_str(",\"long_message_mode\":");
    push_json_string(out, &settings.messages.long_message_mode);
    let _ = write!(
        out,
        ",\"mirc_colors\":{},\"auto_ascii_emotes\":{},\"show_nsfw_emotes\":{},\"ignored\":",
        settings.messages.mirc_colors,
        settings.messages.auto_ascii_emotes,
        settings.messages.show_nsfw_emotes
    );
    push_string_array(out, &settings.messages.ignored);
    out.push_str(",\"default_part\":");
    push_json_string(out, &settings.messages.default_part);
    out.push_str(",\"default_quit\":");
    push_json_string(out, &settings.messages.default_quit);
    let caps = &settings.messages.caps;
    let _ = write!(
        out,
        ",\"caps\":{{\"echo_message\":{},\"message_tags\":{},\"chathistory\":{},\"typing\":{},\"draft_reply\":{},\"draft_react\":{},\"labeled_response\":{},\"away_notify\":{}}}",
        caps.echo_message,
        caps.message_tags,
        caps.chathistory,
        caps.typing,
        caps.draft_reply,
        caps.draft_react,
        caps.labeled_response,
        caps.away_notify
    );
    let n = &settings.notifications;
    let _ = write!(
        out,
        "}},\"notifications\":{{\"enabled\":{},\"mentions_only\":{},\"dm\":{},\"sounds\":{},\"dnd\":{},\"badge\":{},\"active_window_suppress\":{}}}",
        n.enabled, n.mentions_only, n.dm, n.sounds, n.dnd, n.badge, n.active_window_suppress
    );
    out.push_str(",\"shortcuts\":{\"overrides\":{");
    for (idx, (action, keys)) in settings.shortcuts.overrides.iter().enumerate() {
        if idx > 0 {
            out.push(',');
        }
        push_json_string(out, action);
        out.push(':');
        push_json_string(out, keys);
    }
    let h = &settings.history;
    let _ = write!(
        out,
        "}}}},\"history\":{{\"logging\":{},\"retention_days\":{},\"per_network\":{{",
        h.logging, h.retention_days
    );
    for (idx, (network, over)) in h.per_network.iter().enumerate() {
        if idx > 0 {
            out.push(',');
        }
        push_json_string(out, network);
        out.push_str(":{\"logging\":");
        match over.logging {
            Some(value) => {
                let _ = write!(out, "{value}");
            }
            None => out.push_str("null"),
        }
        out.push_str(",\"retention_days\":");
        match over.retention_days {
            Some(value) => {
                let _ = write!(out, "{value}");
            }
            None => out.push_str("null"),
        }
        out.push('}');
    }
    out.push_str("},\"export_format\":");
    push_json_string(out, &h.export_format);
    let p = &settings.privacy;
    out.push_str("},\"privacy\":{\"proxy\":");
    match &p.proxy {
        Some(proxy) => {
            out.push_str("{\"kind\":");
            push_json_string(out, &proxy.kind);
            out.push_str(",\"host\":");
            push_json_string(out, &proxy.host);
            let _ = write!(out, ",\"port\":{}}}", proxy.port);
        }
        None => out.push_str("null"),
    }
    out.push_str(",\"tls_policy\":");
    push_json_string(out, &p.tls_policy);
    let _ = write!(
        out,
        ",\"previews\":{},\"send_typing\":{},\"sanitize\":{},\"use_keyring\":{}",
        p.previews, p.send_typing, p.sanitize, p.use_keyring
    );
    out.push_str("},\"advanced\":{\"raw_log\":");
    let _ = write!(out, "{},\"log_level\":", settings.advanced.raw_log);
    push_json_string(out, &settings.advanced.log_level);
    out.push_str("},\"servers\":[");
    for (idx, server) in settings.servers.iter().enumerate() {
        if idx > 0 {
            out.push(',');
        }
        out.push_str("{\"profile_id\":");
        push_json_string(out, &server.profile_id);
        out.push_str(",\"name\":");
        push_json_string(out, &server.name);
        let _ = write!(out, ",\"byte_limit\":{}}}", server.byte_limit);
    }
    out.push_str("],\"paths\":{\"config_dir\":");
    push_json_string(out, &settings.paths.config_dir);
    out.push_str(",\"data_dir\":");
    push_json_string(out, &settings.paths.data_dir);
    out.push_str(",\"logs_dir\":");
    push_json_string(out, &settings.paths.logs_dir);
    out.push_str(",\"exports_dir\":");
    push_json_string(out, &settings.paths.exports_dir);
    let _ = write!(
        out,
        "}},\"keyring_available\":{},\"keyring_warnings\":",
        settings.keyring_available
    );
    push_string_array(out, &settings.keyring_warnings);
    out.push('}');
}

fn push_opt_u32(out: &mut String, value: Option<u32>) {
    match value {
        Some(number) => {
            let _ = write!(out, "{number}");
        }
        None => out.push_str("null"),
    }
}

fn push_opt_bool(out: &mut String, value: Option<bool>) {
    match value {
        Some(flag) => {
            let _ = write!(out, "{flag}");
        }
        None => out.push_str("null"),
    }
}

fn push_simple_event(out: &mut String, event: &Event) {
    match event {
        Event::ServerStateChanged { server_id, state } => {
            let _ = write!(
                out,
                "{{\"type\":\"server_state_changed\",\"server_id\":{},\"state\":",
                server_id.0
            );
            push_connection_state(out, state);
            out.push('}');
        }
        Event::ServerNetworkStatus {
            server_id,
            rtt_ms,
            tls_enabled,
        } => {
            let _ = write!(
                out,
                "{{\"type\":\"server_network_status\",\"server_id\":{}",
                server_id.0
            );
            match rtt_ms {
                Some(ms) => {
                    let _ = write!(out, ",\"rtt_ms\":{ms}");
                }
                None => out.push_str(",\"rtt_ms\":null"),
            }
            let _ = write!(out, ",\"tls_enabled\":{tls_enabled}}}");
        }
        Event::ChannelListUpdated {
            server_id,
            channels,
        } => {
            let _ = write!(
                out,
                "{{\"type\":\"channel_list_updated\",\"server_id\":{},\"channels\":[",
                server_id.0
            );
            for (idx, ch) in channels.iter().enumerate() {
                if idx > 0 {
                    out.push(',');
                }
                let _ = write!(out, "{{\"id\":{},\"name\":", ch.id.0);
                push_json_string(out, &ch.name);
                let _ = write!(
                    out,
                    ",\"is_direct\":{},\"is_favorite\":{},\"unread_count\":{},\"mention_count\":{},\"modes\":",
                    ch.is_direct, ch.is_favorite, ch.unread_count, ch.mention_count
                );
                push_json_string(out, &ch.modes);
                let _ = write!(out, ",\"member_count\":{}}}", ch.member_count);
            }
            out.push_str("]}");
        }
        Event::ChannelListResults {
            server_id,
            channels,
            done,
            truncated,
        } => {
            let _ = write!(
                out,
                "{{\"type\":\"channel_list_results\",\"server_id\":{},\"channels\":[",
                server_id.0
            );
            for (idx, entry) in channels.iter().enumerate() {
                if idx > 0 {
                    out.push(',');
                }
                out.push_str("{\"name\":");
                push_json_string(out, &entry.name);
                let _ = write!(out, ",\"user_count\":{},\"topic\":", entry.user_count);
                push_json_string(out, &entry.topic);
                out.push('}');
            }
            let _ = write!(out, "],\"done\":{done},\"truncated\":{truncated}}}");
        }
        Event::ChannelMuteChanged {
            server_id,
            channel_id,
            muted,
        } => {
            let _ = write!(
                out,
                "{{\"type\":\"channel_mute_changed\",\"server_id\":{},\"channel_id\":{},\"muted\":{muted}}}",
                server_id.0, channel_id.0
            );
        }
        Event::ReactionUpdated {
            server_id,
            channel_id,
            target_msgid,
            emoji,
            count,
            reacted_by_me,
        } => {
            let _ = write!(
                out,
                "{{\"type\":\"reaction_updated\",\"server_id\":{},\"channel_id\":{},\"target_msgid\":",
                server_id.0, channel_id.0
            );
            push_json_string(out, target_msgid);
            out.push_str(",\"emoji\":");
            push_json_string(out, emoji);
            let _ = write!(
                out,
                ",\"count\":{count},\"reacted_by_me\":{reacted_by_me}}}"
            );
        }
        Event::TypingUpdated {
            server_id,
            channel_id,
            active_typers,
        } => {
            let _ = write!(
                out,
                "{{\"type\":\"typing_updated\",\"server_id\":{},\"channel_id\":{},\"active_typers\":[",
                server_id.0, channel_id.0
            );
            for (idx, nick) in active_typers.iter().enumerate() {
                if idx > 0 {
                    out.push(',');
                }
                push_json_string(out, nick);
            }
            out.push_str("]}");
        }
        Event::ConfigUpdated { revision } => {
            let _ = write!(
                out,
                "{{\"type\":\"config_updated\",\"revision\":{revision}}}"
            );
        }
        Event::ServerProfileUpdated { profile } => {
            out.push_str("{\"type\":\"server_profile_updated\",");
            push_ui_server_profile_fields(out, profile);
            out.push('}');
        }
        Event::UiStateSnapshot { state } => {
            push_ui_state_snapshot(out, state);
        }
        Event::CustomEmojiPacksSnapshot { packs } => {
            out.push_str("{\"type\":\"custom_emoji_packs_snapshot\",\"packs\":[");
            for (pack_index, pack) in packs.iter().take(16).enumerate() {
                if pack_index > 0 {
                    out.push(',');
                }
                out.push_str("{\"id\":");
                push_json_string(out, &pack.id);
                out.push_str(",\"name\":");
                push_json_string(out, &pack.name);
                let _ = write!(out, ",\"nsfw\":{},\"entries\":[", pack.nsfw);
                for (entry_index, entry) in pack.entries.iter().take(256).enumerate() {
                    if entry_index > 0 {
                        out.push(',');
                    }
                    out.push_str("{\"id\":");
                    push_json_string(out, &entry.id);
                    out.push_str(",\"alias\":");
                    push_json_string(out, &entry.alias);
                    out.push_str(",\"label\":");
                    push_json_string(out, &entry.label);
                    out.push_str(",\"mime\":");
                    push_json_string(out, &entry.mime);
                    let _ = write!(out, ",\"nsfw\":{}}}", entry.nsfw);
                }
                out.push_str("]}");
            }
            out.push_str("]}");
        }
        Event::SettingsSnapshot { settings } => {
            push_settings_snapshot(out, settings);
        }
        Event::UiConfigSnapshot {
            theme,
            language,
            density,
            font_scale,
            servers,
        } => {
            out.push_str("{\"type\":\"ui_config_snapshot\",\"theme\":");
            push_json_string(out, theme);
            out.push_str(",\"language\":");
            push_json_string(out, language);
            out.push_str(",\"density\":");
            push_json_string(out, density);
            let scale = if font_scale.is_finite() {
                *font_scale
            } else {
                1.0
            };
            let _ = write!(out, ",\"font_scale\":{scale},\"servers\":[");
            for (idx, server) in servers.iter().enumerate() {
                if idx > 0 {
                    out.push(',');
                }
                out.push('{');
                push_ui_server_profile_fields(out, server);
                out.push('}');
            }
            out.push_str("]}");
        }
        Event::UserFriendlyNotice {
            server_id,
            severity,
            title,
            body,
            action,
            notice_code,
        } => {
            out.push_str("{\"type\":\"user_friendly_notice\",\"server_id\":");
            if let Some(id) = server_id {
                let _ = write!(out, "{}", id.0);
            } else {
                out.push_str("null");
            }
            let sev = match severity {
                NoticeSeverity::Info => "info",
                NoticeSeverity::Warning => "warning",
                NoticeSeverity::Error => "error",
            };
            let _ = write!(out, ",\"severity\":\"{sev}\",\"title\":");
            push_json_string(out, title);
            out.push_str(",\"body\":");
            push_json_string(out, body);
            out.push_str(",\"notice_code\":");
            match notice_code {
                Some(code) => push_json_string(out, code),
                None => out.push_str("null"),
            }
            out.push_str(",\"action\":");
            match action {
                None => out.push_str("null"),
                Some(SuggestedAction::UseAlternateNick(nick)) => {
                    out.push_str("{\"type\":\"use_alternate_nick\",\"nick\":");
                    push_json_string(out, nick);
                    out.push('}');
                }
                Some(SuggestedAction::ReconnectNow(id)) => {
                    let _ = write!(out, "{{\"type\":\"reconnect_now\",\"server_id\":{}}}", id.0);
                }
                Some(SuggestedAction::EditCredentials(id)) => {
                    let _ = write!(
                        out,
                        "{{\"type\":\"edit_credentials\",\"server_id\":{}}}",
                        id.0
                    );
                }
            }
            out.push('}');
        }
        Event::MessageDeliveryUpdated {
            server_id,
            channel_id,
            msg_id,
            server_msgid,
            delivery,
        } => {
            let _ = write!(
                out,
                "{{\"type\":\"message_delivery_updated\",\"server_id\":{},\"channel_id\":{},\"msg_id\":{},\"server_msgid\":",
                server_id.0, channel_id.0, msg_id.0
            );
            match server_msgid {
                Some(value) => push_json_string(out, value),
                None => out.push_str("null"),
            }
            let _ = write!(out, ",\"delivery\":\"{}\"}}", delivery.as_str());
        }
        _ => {}
    }
}

/// Encodes a single [`Event`] into one or more bounded event JSON objects.
///
/// Events carrying collections (messages, members, topic spans, hits,
/// quick-switch items) are chunked into multiple objects of the same type,
/// preserving order and correlation fields.
fn channel_list_entry_json(entry: &ChannelListEntry) -> String {
    let mut out = String::with_capacity(entry.name.len() + entry.topic.len() + 48);
    out.push_str("{\"name\":");
    push_json_string(&mut out, &entry.name);
    let _ = write!(out, ",\"user_count\":{},\"topic\":", entry.user_count);
    push_json_string(&mut out, &entry.topic);
    out.push('}');
    out
}

fn build_channel_list_results_event(
    server_id: u32,
    entries: &[String],
    done: bool,
    truncated: bool,
) -> String {
    let mut out = String::with_capacity(128);
    let _ = write!(
        out,
        "{{\"type\":\"channel_list_results\",\"server_id\":{server_id},\"channels\":["
    );
    for (idx, entry) in entries.iter().enumerate() {
        if idx > 0 {
            out.push(',');
        }
        out.push_str(entry);
    }
    let _ = write!(out, "],\"done\":{done},\"truncated\":{truncated}}}");
    out
}

fn encode_channel_list_results(
    server_id: u32,
    channels: &[ChannelListEntry],
    done: bool,
    truncated: bool,
) -> Vec<String> {
    let pieces: Vec<String> = channels.iter().map(channel_list_entry_json).collect();
    if pieces.is_empty() {
        return vec![build_channel_list_results_event(
            server_id,
            &[],
            done,
            truncated,
        )];
    }
    let mut ranges = Vec::new();
    let mut start = 0usize;
    while start < pieces.len() {
        let mut end = start;
        let mut payload_len = 0usize;
        while end < pieces.len() && end - start < MAX_CHANNEL_LIST_PER_FRAME {
            let extra = if end == start {
                pieces[end].len()
            } else {
                pieces[end].len() + 1
            };
            if end > start && payload_len + extra > EVENT_PAYLOAD_BUDGET {
                break;
            }
            payload_len += extra;
            end += 1;
        }
        ranges.push((start, end));
        start = end;
    }
    let last_chunk = ranges.len().saturating_sub(1);
    ranges
        .into_iter()
        .enumerate()
        .map(|(chunk_idx, (start, end))| {
            build_channel_list_results_event(
                server_id,
                &pieces[start..end],
                done && chunk_idx == last_chunk,
                truncated,
            )
        })
        .collect()
}

fn raw_log_entry_json(entry: &RawLogEntry) -> String {
    let mut out = String::with_capacity(entry.line.len() + 96);
    let _ = write!(
        out,
        "{{\"server_id\":{},\"direction\":\"{}\",\"timestamp_ms\":{},\"line\":",
        entry.server_id.0,
        entry.direction.as_str(),
        entry.timestamp_ms
    );
    push_json_string(&mut out, &entry.line);
    out.push('}');
    out
}

fn encode_raw_log_lines(request_id: u64, entries: &[RawLogEntry], done: bool) -> Vec<String> {
    let pieces: Vec<String> = entries.iter().map(raw_log_entry_json).collect();
    if pieces.is_empty() {
        return vec![format!(
            "{{\"type\":\"raw_log_lines\",\"request_id\":{request_id},\"entries\":[],\"done\":{done}}}"
        )];
    }
    let mut ranges = Vec::new();
    let mut start = 0usize;
    while start < pieces.len() {
        let mut end = start;
        let mut payload_len = 0usize;
        while end < pieces.len() && end - start < MAX_RAW_LOG_PER_FRAME {
            let extra = if end == start {
                pieces[end].len()
            } else {
                pieces[end].len() + 1
            };
            if end > start && payload_len + extra > EVENT_PAYLOAD_BUDGET {
                break;
            }
            payload_len += extra;
            end += 1;
        }
        ranges.push((start, end));
        start = end;
    }
    let last_chunk = ranges.len().saturating_sub(1);
    ranges
        .into_iter()
        .enumerate()
        .map(|(chunk_idx, (start, end))| {
            let chunk_done = done && chunk_idx == last_chunk;
            let mut out = String::with_capacity(128);
            let _ = write!(
                out,
                "{{\"type\":\"raw_log_lines\",\"request_id\":{request_id},\"entries\":["
            );
            for (idx, piece) in pieces[start..end].iter().enumerate() {
                if idx > 0 {
                    out.push(',');
                }
                out.push_str(piece);
            }
            let _ = write!(out, "],\"done\":{chunk_done}}}");
            out
        })
        .collect()
}

fn encode_event(event: &Event) -> Vec<String> {
    match event {
        Event::MessagesAppended {
            server_id,
            channel_id,
            messages,
            unread_delta,
            mention_delta,
        } => encode_messages_appended(
            server_id.0,
            channel_id.0,
            messages,
            *unread_delta,
            *mention_delta,
        ),
        Event::HistoryWindowLoaded {
            server_id,
            channel_id,
            messages,
            has_more_before,
            read_marker,
        } => encode_history_window_loaded(
            server_id.0,
            channel_id.0,
            messages,
            *has_more_before,
            *read_marker,
        ),
        Event::ThreadLoaded {
            request_id,
            server_id,
            channel_id,
            root,
            replies,
        } => encode_thread_loaded(
            *request_id,
            server_id.0,
            channel_id.0,
            root.as_ref(),
            replies,
        ),
        Event::TopicChanged {
            server_id,
            channel_id,
            topic_spans,
            set_by,
        } => encode_topic_changed(server_id.0, channel_id.0, topic_spans, set_by.as_deref()),
        Event::MembersDelta {
            server_id,
            channel_id,
            added,
            removed,
            updated,
        } => {
            let removed_keys: Vec<&str> = removed.iter().map(|key| key.as_str()).collect();
            encode_members_delta(server_id.0, channel_id.0, added, &removed_keys, updated)
        }
        Event::SearchResults { request_id, hits } => encode_search_results(*request_id, hits),
        Event::QuickSwitchResults { items } => encode_quick_switch_results(items),
        Event::ChannelListResults {
            server_id,
            channels,
            done,
            truncated,
        } => encode_channel_list_results(server_id.0, channels, *done, *truncated),
        Event::RawLogLines {
            request_id,
            entries,
            done,
        } => encode_raw_log_lines(*request_id, entries, *done),
        _ => {
            let mut out = String::new();
            push_simple_event(&mut out, event);
            vec![out]
        }
    }
}

fn is_standalone_event(event: &Event) -> bool {
    matches!(
        event,
        Event::MessagesAppended { .. }
            | Event::HistoryWindowLoaded { .. }
            | Event::ThreadLoaded { .. }
            | Event::TopicChanged { .. }
            | Event::MembersDelta { .. }
            | Event::SearchResults { .. }
            | Event::QuickSwitchResults { .. }
            | Event::ChannelListResults { .. }
            | Event::RawLogLines { .. }
    )
}

fn wrap_single_event(event_json: &str) -> String {
    let mut frame = String::with_capacity(event_json.len() + FRAME_WRAPPER_BYTES);
    frame.push_str("{\"events\":[");
    frame.push_str(event_json);
    frame.push_str("]}");
    frame
}

fn wrap_events_content(content: &str) -> String {
    let mut frame = String::with_capacity(content.len() + FRAME_WRAPPER_BYTES);
    frame.push_str("{\"events\":[");
    frame.push_str(content);
    frame.push_str("]}");
    frame
}

fn flush_pending_events(pending: &mut Vec<String>, frames: &mut Vec<String>) {
    if pending.is_empty() {
        return;
    }
    let mut content = String::new();
    for event_json in pending.drain(..) {
        if !content.is_empty() {
            let projected = FRAME_WRAPPER_BYTES + content.len() + 1 + event_json.len();
            if projected > FRAME_BUDGET {
                frames.push(wrap_events_content(&content));
                content.clear();
            }
        }
        if !content.is_empty() {
            content.push(',');
        }
        content.push_str(&event_json);
        if !content.is_empty() && FRAME_WRAPPER_BYTES + content.len() > FRAME_BUDGET {
            frames.push(wrap_events_content(&content));
            content.clear();
        }
    }
    if !content.is_empty() {
        frames.push(wrap_events_content(&content));
    }
}

/// Serializes an [`EventBatch`] into deterministic JSON within a single frame.
///
/// Oversized payloads are still chunked into consecutive event objects of the
/// same type inside that frame. Callers that dispatch frames over IPC should
/// use [`encode_event_batch_chunked`] to keep every individual frame within
/// [`MAX_ENCODED_FRAME_BYTES`].
#[must_use]
pub fn encode_event_batch(batch: &EventBatch) -> String {
    let mut content = String::with_capacity(32 + batch.events.len() * 64);
    for event in &batch.events {
        for part in encode_event(event) {
            if !content.is_empty() {
                content.push(',');
            }
            content.push_str(&part);
        }
    }
    wrap_events_content(&content)
}

/// Serializes an [`EventBatch`] into one or more deterministic JSON frames.
///
/// Every returned frame is a complete `{"events":[...]}` batch no larger than
/// [`MAX_ENCODED_FRAME_BYTES`] (in practice capped at 64 KiB so each frame also
/// passes [`validate_json_frame`]). Event order is preserved; chunked events
/// emit their parts in order with per-frame count limits (`50` messages,
/// `256` members, `200` search hits). An empty batch yields a single empty
/// frame `{"events":[]}`.
#[must_use]
pub fn encode_event_batch_chunked(batch: &EventBatch) -> Vec<String> {
    let mut frames = Vec::new();
    let mut pending: Vec<String> = Vec::new();
    for event in &batch.events {
        let parts = encode_event(event);
        let standalone = is_standalone_event(event) || parts.len() > 1;
        if standalone {
            flush_pending_events(&mut pending, &mut frames);
            for part in parts {
                frames.push(wrap_single_event(&part));
            }
        } else {
            pending.extend(parts);
        }
    }
    flush_pending_events(&mut pending, &mut frames);
    if frames.is_empty() {
        frames.push("{\"events\":[]}".to_owned());
    }
    frames
}

/// Validates an incoming JSON frame against byte size and nesting depth limits.
pub fn validate_json_frame(input: &str) -> Result<(), JsonCodecError> {
    if input.len() > MAX_JSON_BYTES {
        return Err(JsonCodecError::InputTooLarge {
            actual: input.len(),
            limit: MAX_JSON_BYTES,
        });
    }

    let trimmed = input.trim();
    if trimmed.is_empty() {
        return Err(JsonCodecError::InvalidSyntax("empty frame".to_owned()));
    }

    let mut depth: usize = 0;
    let mut in_string = false;
    let mut escaped = false;
    let mut stack: Vec<char> = Vec::with_capacity(MAX_JSON_DEPTH);

    for ch in trimmed.chars() {
        if in_string {
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                in_string = false;
            }
            continue;
        }

        match ch {
            '"' => in_string = true,
            '{' | '[' => {
                depth += 1;
                if depth > MAX_JSON_DEPTH {
                    return Err(JsonCodecError::DepthExceeded {
                        limit: MAX_JSON_DEPTH,
                    });
                }
                stack.push(ch);
            }
            '}' => {
                if stack.pop() != Some('{') {
                    return Err(JsonCodecError::InvalidSyntax("mismatched '}'".to_owned()));
                }
                depth -= 1;
            }
            ']' => {
                if stack.pop() != Some('[') {
                    return Err(JsonCodecError::InvalidSyntax("mismatched ']'".to_owned()));
                }
                depth -= 1;
            }
            _ => {}
        }
    }

    if in_string {
        return Err(JsonCodecError::InvalidSyntax(
            "unterminated string literal".to_owned(),
        ));
    }
    if !stack.is_empty() {
        return Err(JsonCodecError::InvalidSyntax(
            "unclosed object or array".to_owned(),
        ));
    }

    Ok(())
}

enum JsonValue {
    Null,
    Bool(bool),
    Number(String),
    String(String),
    Array(Vec<JsonValue>),
    Object(Vec<(String, JsonValue)>),
}

impl JsonValue {
    fn as_object(&self) -> Option<&[(String, JsonValue)]> {
        match self {
            Self::Object(entries) => Some(entries),
            _ => None,
        }
    }

    fn as_array(&self) -> Option<&[JsonValue]> {
        match self {
            Self::Array(items) => Some(items),
            _ => None,
        }
    }
}

fn object_get<'a>(entries: &'a [(String, JsonValue)], key: &str) -> Option<&'a JsonValue> {
    entries
        .iter()
        .find(|(name, _)| name == key)
        .map(|(_, value)| value)
}

struct JsonParser {
    chars: Vec<char>,
    pos: usize,
}

impl JsonParser {
    fn new(input: &str) -> Self {
        Self {
            chars: input.chars().collect(),
            pos: 0,
        }
    }

    fn parse_document(mut self) -> Result<JsonValue, JsonCodecError> {
        self.skip_ws();
        let value = self.parse_value(0)?;
        self.skip_ws();
        if self.pos != self.chars.len() {
            return Err(JsonCodecError::InvalidSyntax(
                "trailing characters after JSON value".to_owned(),
            ));
        }
        Ok(value)
    }

    fn peek(&self) -> Option<char> {
        self.chars.get(self.pos).copied()
    }

    fn next(&mut self) -> Option<char> {
        let ch = self.peek()?;
        self.pos += 1;
        Some(ch)
    }

    fn skip_ws(&mut self) {
        while matches!(self.peek(), Some(' ' | '\t' | '\n' | '\r')) {
            self.pos += 1;
        }
    }

    fn parse_value(&mut self, depth: usize) -> Result<JsonValue, JsonCodecError> {
        self.skip_ws();
        let Some(ch) = self.peek() else {
            return Err(JsonCodecError::InvalidSyntax(
                "unexpected end of input".to_owned(),
            ));
        };
        match ch {
            '{' => self.parse_object(depth + 1),
            '[' => self.parse_array(depth + 1),
            '"' => Ok(JsonValue::String(self.parse_string()?)),
            't' | 'f' | 'n' => self.parse_literal(),
            '-' | '0'..='9' => self.parse_number(),
            other => Err(JsonCodecError::InvalidSyntax(format!(
                "unexpected character '{other}'"
            ))),
        }
    }

    fn parse_object(&mut self, depth: usize) -> Result<JsonValue, JsonCodecError> {
        if depth > MAX_JSON_DEPTH {
            return Err(JsonCodecError::DepthExceeded {
                limit: MAX_JSON_DEPTH,
            });
        }
        self.next(); // '{'
        let mut entries = Vec::new();
        self.skip_ws();
        if self.peek() == Some('}') {
            self.next();
            return Ok(JsonValue::Object(entries));
        }
        loop {
            self.skip_ws();
            if self.peek() != Some('"') {
                return Err(JsonCodecError::InvalidSyntax(
                    "expected string key in object".to_owned(),
                ));
            }
            let key = self.parse_string()?;
            self.skip_ws();
            if self.next() != Some(':') {
                return Err(JsonCodecError::InvalidSyntax(
                    "expected ':' after object key".to_owned(),
                ));
            }
            let value = self.parse_value(depth)?;
            entries.push((key, value));
            self.skip_ws();
            match self.next() {
                Some(',') => continue,
                Some('}') => break,
                _ => {
                    return Err(JsonCodecError::InvalidSyntax(
                        "expected ',' or '}' in object".to_owned(),
                    ));
                }
            }
        }
        Ok(JsonValue::Object(entries))
    }

    fn parse_array(&mut self, depth: usize) -> Result<JsonValue, JsonCodecError> {
        if depth > MAX_JSON_DEPTH {
            return Err(JsonCodecError::DepthExceeded {
                limit: MAX_JSON_DEPTH,
            });
        }
        self.next(); // '['
        let mut items = Vec::new();
        self.skip_ws();
        if self.peek() == Some(']') {
            self.next();
            return Ok(JsonValue::Array(items));
        }
        loop {
            let value = self.parse_value(depth)?;
            items.push(value);
            self.skip_ws();
            match self.next() {
                Some(',') => continue,
                Some(']') => break,
                _ => {
                    return Err(JsonCodecError::InvalidSyntax(
                        "expected ',' or ']' in array".to_owned(),
                    ));
                }
            }
        }
        Ok(JsonValue::Array(items))
    }

    fn parse_literal(&mut self) -> Result<JsonValue, JsonCodecError> {
        let start = self.pos;
        while matches!(self.peek(), Some('a'..='z')) {
            self.pos += 1;
        }
        let word: String = self.chars[start..self.pos].iter().collect();
        match word.as_str() {
            "true" => Ok(JsonValue::Bool(true)),
            "false" => Ok(JsonValue::Bool(false)),
            "null" => Ok(JsonValue::Null),
            _ => Err(JsonCodecError::InvalidSyntax(format!(
                "invalid literal '{word}'"
            ))),
        }
    }

    fn parse_number(&mut self) -> Result<JsonValue, JsonCodecError> {
        let start = self.pos;
        if self.peek() == Some('-') {
            self.pos += 1;
        }
        match self.peek() {
            Some('0') => {
                self.pos += 1;
                if matches!(self.peek(), Some('0'..='9')) {
                    return Err(JsonCodecError::InvalidSyntax(
                        "leading zeros are not allowed in numbers".to_owned(),
                    ));
                }
            }
            Some('1'..='9') => {
                while matches!(self.peek(), Some('0'..='9')) {
                    self.pos += 1;
                }
            }
            _ => {
                return Err(JsonCodecError::InvalidSyntax(
                    "expected digit in number".to_owned(),
                ));
            }
        }
        if self.peek() == Some('.') {
            self.pos += 1;
            if !matches!(self.peek(), Some('0'..='9')) {
                return Err(JsonCodecError::InvalidSyntax(
                    "expected digit after decimal point".to_owned(),
                ));
            }
            while matches!(self.peek(), Some('0'..='9')) {
                self.pos += 1;
            }
        }
        if matches!(self.peek(), Some('e' | 'E')) {
            self.pos += 1;
            if matches!(self.peek(), Some('+' | '-')) {
                self.pos += 1;
            }
            if !matches!(self.peek(), Some('0'..='9')) {
                return Err(JsonCodecError::InvalidSyntax(
                    "expected digit in exponent".to_owned(),
                ));
            }
            while matches!(self.peek(), Some('0'..='9')) {
                self.pos += 1;
            }
        }
        let raw: String = self.chars[start..self.pos].iter().collect();
        Ok(JsonValue::Number(raw))
    }

    fn parse_string(&mut self) -> Result<String, JsonCodecError> {
        if self.next() != Some('"') {
            return Err(JsonCodecError::InvalidSyntax(
                "expected string literal".to_owned(),
            ));
        }
        let mut out = String::new();
        loop {
            let Some(ch) = self.next() else {
                return Err(JsonCodecError::InvalidSyntax(
                    "unterminated string literal".to_owned(),
                ));
            };
            match ch {
                '"' => return Ok(out),
                '\\' => {
                    let Some(esc) = self.next() else {
                        return Err(JsonCodecError::InvalidSyntax(
                            "unterminated escape sequence".to_owned(),
                        ));
                    };
                    match esc {
                        '"' => out.push('"'),
                        '\\' => out.push('\\'),
                        '/' => out.push('/'),
                        'b' => out.push('\u{08}'),
                        'f' => out.push('\u{0C}'),
                        'n' => out.push('\n'),
                        'r' => out.push('\r'),
                        't' => out.push('\t'),
                        'u' => {
                            let code = self.parse_hex4()?;
                            let scalar = if (0xD800..=0xDBFF).contains(&code) {
                                if self.next() != Some('\\') || self.next() != Some('u') {
                                    return Err(JsonCodecError::InvalidSyntax(
                                        "missing low surrogate after high surrogate".to_owned(),
                                    ));
                                }
                                let low = self.parse_hex4()?;
                                if !(0xDC00..=0xDFFF).contains(&low) {
                                    return Err(JsonCodecError::InvalidSyntax(
                                        "invalid low surrogate".to_owned(),
                                    ));
                                }
                                0x10000
                                    + ((u32::from(code) - 0xD800) << 10)
                                    + (u32::from(low) - 0xDC00)
                            } else {
                                u32::from(code)
                            };
                            let Some(decoded) = char::from_u32(scalar) else {
                                return Err(JsonCodecError::InvalidSyntax(
                                    "invalid unicode escape".to_owned(),
                                ));
                            };
                            out.push(decoded);
                        }
                        other => {
                            return Err(JsonCodecError::InvalidSyntax(format!(
                                "unknown escape sequence '\\{other}'"
                            )));
                        }
                    }
                }
                c if (c as u32) < 0x20 => {
                    return Err(JsonCodecError::InvalidSyntax(
                        "unescaped control character in string".to_owned(),
                    ));
                }
                other => out.push(other),
            }
        }
    }

    fn parse_hex4(&mut self) -> Result<u16, JsonCodecError> {
        let mut value: u16 = 0;
        for _ in 0..4 {
            let Some(ch) = self.next() else {
                return Err(JsonCodecError::InvalidSyntax(
                    "incomplete unicode escape".to_owned(),
                ));
            };
            let digit = ch.to_digit(16).ok_or_else(|| {
                JsonCodecError::InvalidSyntax("invalid hex digit in unicode escape".to_owned())
            })?;
            value = (value << 4) | (digit as u16);
        }
        Ok(value)
    }
}

fn invalid_field(message: impl Into<String>) -> JsonCodecError {
    JsonCodecError::InvalidField(message.into())
}

fn optional_object<'a>(
    entries: &'a [(String, JsonValue)],
    key: &str,
) -> Result<Option<&'a [(String, JsonValue)]>, JsonCodecError> {
    match object_get(entries, key) {
        None => Ok(None),
        Some(value) => value
            .as_object()
            .map(Some)
            .ok_or_else(|| invalid_field(format!("'{key}' must be a JSON object"))),
    }
}

fn opt_string(
    entries: &[(String, JsonValue)],
    key: &str,
) -> Result<Option<String>, JsonCodecError> {
    match object_get(entries, key) {
        None => Ok(None),
        Some(JsonValue::String(value)) => Ok(Some(value.clone())),
        Some(_) => Err(invalid_field(format!("'{key}' must be a string"))),
    }
}

fn opt_bool(entries: &[(String, JsonValue)], key: &str) -> Result<Option<bool>, JsonCodecError> {
    match object_get(entries, key) {
        None => Ok(None),
        Some(JsonValue::Bool(value)) => Ok(Some(*value)),
        Some(_) => Err(invalid_field(format!("'{key}' must be a boolean"))),
    }
}

fn opt_u32(entries: &[(String, JsonValue)], key: &str) -> Result<Option<u32>, JsonCodecError> {
    match object_get(entries, key) {
        None => Ok(None),
        Some(JsonValue::Number(raw)) => raw
            .parse::<u32>()
            .map(Some)
            .map_err(|_| invalid_field(format!("'{key}' must be an unsigned 32-bit integer"))),
        Some(_) => Err(invalid_field(format!("'{key}' must be a number"))),
    }
}

fn opt_u16(entries: &[(String, JsonValue)], key: &str) -> Result<Option<u16>, JsonCodecError> {
    match object_get(entries, key) {
        None => Ok(None),
        Some(JsonValue::Number(raw)) => raw
            .parse::<u16>()
            .map(Some)
            .map_err(|_| invalid_field(format!("'{key}' must be an integer between 0 and 65535"))),
        Some(_) => Err(invalid_field(format!("'{key}' must be a number"))),
    }
}

fn opt_usize(entries: &[(String, JsonValue)], key: &str) -> Result<Option<usize>, JsonCodecError> {
    match object_get(entries, key) {
        None => Ok(None),
        Some(JsonValue::Number(raw)) => raw
            .parse::<usize>()
            .map(Some)
            .map_err(|_| invalid_field(format!("'{key}' must be a non-negative integer"))),
        Some(_) => Err(invalid_field(format!("'{key}' must be a number"))),
    }
}

fn opt_f32(entries: &[(String, JsonValue)], key: &str) -> Result<Option<f32>, JsonCodecError> {
    match object_get(entries, key) {
        None => Ok(None),
        Some(JsonValue::Number(raw)) => {
            let parsed = raw
                .parse::<f32>()
                .map_err(|_| invalid_field(format!("'{key}' must be a number")))?;
            if !parsed.is_finite() {
                return Err(invalid_field(format!("'{key}' must be a finite number")));
            }
            Ok(Some(parsed))
        }
        Some(_) => Err(invalid_field(format!("'{key}' must be a number"))),
    }
}

fn opt_string_array(
    entries: &[(String, JsonValue)],
    key: &str,
) -> Result<Option<Vec<String>>, JsonCodecError> {
    let Some(value) = object_get(entries, key) else {
        return Ok(None);
    };
    let Some(items) = value.as_array() else {
        return Err(invalid_field(format!("'{key}' must be an array")));
    };
    let mut out = Vec::with_capacity(items.len());
    for item in items {
        let JsonValue::String(text) = item else {
            return Err(invalid_field(format!("'{key}' entries must be strings")));
        };
        out.push(text.clone());
    }
    Ok(Some(out))
}

fn opt_string_map(
    entries: &[(String, JsonValue)],
    key: &str,
) -> Result<Option<BTreeMap<String, String>>, JsonCodecError> {
    let Some(value) = object_get(entries, key) else {
        return Ok(None);
    };
    let Some(map_entries) = value.as_object() else {
        return Err(invalid_field(format!("'{key}' must be an object")));
    };
    let mut out = BTreeMap::new();
    for (map_key, map_value) in map_entries {
        let JsonValue::String(text) = map_value else {
            return Err(invalid_field(format!("'{key}.{map_key}' must be a string")));
        };
        out.insert(map_key.clone(), text.clone());
    }
    Ok(Some(out))
}

fn push_opt_json_string(out: &mut String, value: Option<&str>) {
    match value {
        Some(text) => push_json_string(out, text),
        None => out.push_str("null"),
    }
}

fn push_string_array(out: &mut String, items: &[String]) {
    out.push('[');
    for (idx, item) in items.iter().enumerate() {
        if idx > 0 {
            out.push(',');
        }
        push_json_string(out, item);
    }
    out.push(']');
}

/// Serializes all secret-free profile fields consumed by the network modal.
///
/// Secrets and channel keys are intentionally excluded from the wire format.
fn push_ui_server_profile_fields(out: &mut String, server: &UiServerProfile) {
    let _ = write!(out, "\"server_id\":{},\"profile_id\":", server.server_id.0);
    push_json_string(out, &server.profile_id);
    out.push_str(",\"name\":");
    push_json_string(out, &server.name);
    out.push_str(",\"host\":");
    push_json_string(out, &server.host);
    let _ = write!(
        out,
        ",\"port\":{},\"tls\":{},\"accent_color\":",
        server.port, server.tls
    );
    match server.accent_color.as_deref() {
        Some(hex) if is_hex_color(hex) => push_json_string(out, hex),
        _ => out.push_str("null"),
    }
    out.push_str(",\"accent_fg\":");
    match server.accent_fg.as_deref() {
        Some(hex) if is_hex_color(hex) => push_json_string(out, hex),
        _ => out.push_str("null"),
    }
    out.push_str(",\"nick\":");
    push_json_string(out, &server.nick);
    out.push_str(",\"alt_nicks\":");
    push_string_array(out, &server.alt_nicks);
    out.push_str(",\"username\":");
    push_opt_json_string(out, server.username.as_deref());
    out.push_str(",\"realname\":");
    push_opt_json_string(out, server.realname.as_deref());
    out.push_str(",\"sasl_username\":");
    push_opt_json_string(out, server.sasl_username.as_deref());
    out.push_str(",\"sasl_mechanism\":");
    push_opt_json_string(out, server.sasl_mechanism.as_deref());
    let _ = write!(
        out,
        ",\"has_sasl_password\":{},\"has_server_password\":{},\"autoconnect\":{},\"perform\":",
        server.has_sasl_password, server.has_server_password, server.autoconnect
    );
    push_string_array(out, &server.perform);
    let _ = write!(out, ",\"reconnect\":{},\"proxy_kind\":", server.reconnect);
    push_opt_json_string(out, server.proxy_kind.as_deref());
    out.push_str(",\"proxy_host\":");
    push_opt_json_string(out, server.proxy_host.as_deref());
    out.push_str(",\"proxy_port\":");
    match server.proxy_port {
        Some(port) => {
            let _ = write!(out, "{port}");
        }
        None => out.push_str("null"),
    }
    out.push_str(",\"encoding\":");
    push_json_string(out, &server.encoding);
    let _ = write!(out, ",\"byte_limit\":{},\"auto_join\":", server.byte_limit);
    let stripped: Vec<String> = server
        .auto_join
        .iter()
        .map(|entry| {
            let trimmed = entry.trim();
            match trimmed.split_once(':') {
                Some((channel, _)) if !channel.is_empty() => channel.to_owned(),
                _ => trimmed.to_owned(),
            }
        })
        .collect();
    push_string_array(out, &stripped);
}

fn decode_general(entries: &[(String, JsonValue)]) -> Result<GeneralPatch, JsonCodecError> {
    Ok(GeneralPatch {
        language: opt_string(entries, "language")?,
        close_to_tray: opt_bool(entries, "close_to_tray")?,
        autostart: opt_bool(entries, "autostart")?,
        confirm_close: opt_bool(entries, "confirm_close")?,
        link_behavior: opt_string(entries, "link_behavior")?,
    })
}

fn decode_appearance(entries: &[(String, JsonValue)]) -> Result<AppearancePatch, JsonCodecError> {
    Ok(AppearancePatch {
        theme: opt_string(entries, "theme")?,
        density: opt_string(entries, "density")?,
        font_scale: opt_f32(entries, "font_scale")?,
        ui_font_size: opt_u32(entries, "ui_font_size")?,
        chat_font_size: opt_u32(entries, "chat_font_size")?,
        time_format: opt_string(entries, "time_format")?,
        nick_colors: opt_bool(entries, "nick_colors")?,
        avatars: opt_bool(entries, "avatars")?,
        panel_visibility: opt_string(entries, "panel_visibility")?,
        jumbo_emoji: opt_bool(entries, "jumbo_emoji")?,
        emoji_style: opt_string(entries, "emoji_style")?,
        skin_tone: opt_string(entries, "skin_tone")?,
    })
}

fn decode_cap_toggles(entries: &[(String, JsonValue)]) -> Result<CapTogglePatch, JsonCodecError> {
    Ok(CapTogglePatch {
        echo_message: opt_bool(entries, "echo_message")?,
        message_tags: opt_bool(entries, "message_tags")?,
        chathistory: opt_bool(entries, "chathistory")?,
        typing: opt_bool(entries, "typing")?,
        draft_reply: opt_bool(entries, "draft_reply")?,
        draft_react: opt_bool(entries, "draft_react")?,
        labeled_response: opt_bool(entries, "labeled_response")?,
        away_notify: opt_bool(entries, "away_notify")?,
    })
}

fn decode_messages(entries: &[(String, JsonValue)]) -> Result<MessagesPatch, JsonCodecError> {
    let caps = optional_object(entries, "caps")?
        .map(decode_cap_toggles)
        .transpose()?;
    Ok(MessagesPatch {
        highlights: opt_string_array(entries, "highlights")?,
        system_events: opt_string(entries, "system_events")?,
        enter_mode: opt_string(entries, "enter_mode")?,
        long_message_mode: opt_string(entries, "long_message_mode")?,
        mirc_colors: opt_bool(entries, "mirc_colors")?,
        auto_ascii_emotes: opt_bool(entries, "auto_ascii_emotes")?,
        show_nsfw_emotes: opt_bool(entries, "show_nsfw_emotes")?,
        ignored: opt_string_array(entries, "ignored")?,
        default_part: opt_string(entries, "default_part")?,
        default_quit: opt_string(entries, "default_quit")?,
        caps,
    })
}

fn decode_notifications(
    entries: &[(String, JsonValue)],
) -> Result<NotificationsPatch, JsonCodecError> {
    Ok(NotificationsPatch {
        enabled: opt_bool(entries, "enabled")?,
        mentions_only: opt_bool(entries, "mentions_only")?,
        dm: opt_bool(entries, "dm")?,
        sounds: opt_bool(entries, "sounds")?,
        dnd: opt_bool(entries, "dnd")?,
        badge: opt_bool(entries, "badge")?,
        active_window_suppress: opt_bool(entries, "active_window_suppress")?,
    })
}

fn decode_shortcuts(entries: &[(String, JsonValue)]) -> Result<ShortcutsPatch, JsonCodecError> {
    Ok(ShortcutsPatch {
        overrides: opt_string_map(entries, "overrides")?,
    })
}

fn decode_history(entries: &[(String, JsonValue)]) -> Result<HistoryPatch, JsonCodecError> {
    let mut per_network = None;
    if let Some(value) = object_get(entries, "per_network") {
        let Some(networks) = value.as_object() else {
            return Err(invalid_field("'per_network' must be an object"));
        };
        let mut map = BTreeMap::new();
        for (network, override_value) in networks {
            let Some(over_entries) = override_value.as_object() else {
                return Err(invalid_field(format!(
                    "'per_network.{network}' must be an object"
                )));
            };
            map.insert(
                network.clone(),
                HistoryOverridePatch {
                    logging: opt_bool(over_entries, "logging")?,
                    retention_days: opt_u32(over_entries, "retention_days")?,
                },
            );
        }
        per_network = Some(map);
    }
    Ok(HistoryPatch {
        logging: opt_bool(entries, "logging")?,
        retention_days: opt_u32(entries, "retention_days")?,
        per_network,
        export_format: opt_string(entries, "export_format")?,
    })
}

fn decode_privacy(entries: &[(String, JsonValue)]) -> Result<PrivacyPatch, JsonCodecError> {
    Ok(PrivacyPatch {
        proxy_enabled: opt_bool(entries, "proxy_enabled")?,
        proxy_kind: opt_string(entries, "proxy_kind")?,
        proxy_host: opt_string(entries, "proxy_host")?,
        proxy_port: opt_u16(entries, "proxy_port")?,
        tls_policy: opt_string(entries, "tls_policy")?,
        previews: opt_bool(entries, "previews")?,
        send_typing: opt_bool(entries, "send_typing")?,
        sanitize: opt_bool(entries, "sanitize")?,
        use_keyring: opt_bool(entries, "use_keyring")?,
    })
}

fn decode_advanced(entries: &[(String, JsonValue)]) -> Result<AdvancedPatch, JsonCodecError> {
    Ok(AdvancedPatch {
        raw_log: opt_bool(entries, "raw_log")?,
        log_level: opt_string(entries, "log_level")?,
    })
}

fn decode_server_patch(entries: &[(String, JsonValue)]) -> Result<ServerPatch, JsonCodecError> {
    let id_value = match object_get(entries, "id") {
        Some(value) => Some(value),
        None => object_get(entries, "profile_id"),
    };
    let Some(JsonValue::String(id)) = id_value else {
        return Err(invalid_field("server patch requires a string 'id'"));
    };
    Ok(ServerPatch {
        id: id.clone(),
        name: opt_string(entries, "name")?,
        host: opt_string(entries, "host")?,
        port: opt_u16(entries, "port")?,
        tls: opt_bool(entries, "tls")?,
        nick: opt_string(entries, "nick")?,
        alt_nicks: opt_string_array(entries, "alt_nicks")?,
        username: opt_string(entries, "username")?,
        realname: opt_string(entries, "realname")?,
        sasl_username: opt_string(entries, "sasl_username")?,
        sasl_password: opt_string(entries, "sasl_password")?,
        sasl_mechanism: opt_string(entries, "sasl_mechanism")?,
        server_password: opt_string(entries, "server_password")?,
        autoconnect: opt_bool(entries, "autoconnect")?,
        perform: opt_string_array(entries, "perform")?,
        reconnect: opt_bool(entries, "reconnect")?,
        proxy_enabled: opt_bool(entries, "proxy_enabled")?,
        proxy_kind: opt_string(entries, "proxy_kind")?,
        proxy_host: opt_string(entries, "proxy_host")?,
        proxy_port: opt_u16(entries, "proxy_port")?,
        encoding: opt_string(entries, "encoding")?,
        byte_limit: opt_usize(entries, "byte_limit")?,
        auto_join: opt_string_array(entries, "auto_join")?,
    })
}

fn decode_patch(entries: &[(String, JsonValue)]) -> Result<ConfigPatch, JsonCodecError> {
    let general = optional_object(entries, "general")?
        .map(decode_general)
        .transpose()?;
    let appearance = optional_object(entries, "appearance")?
        .map(decode_appearance)
        .transpose()?;
    let messages = optional_object(entries, "messages")?
        .map(decode_messages)
        .transpose()?;
    let notifications = optional_object(entries, "notifications")?
        .map(decode_notifications)
        .transpose()?;
    let shortcuts = optional_object(entries, "shortcuts")?
        .map(decode_shortcuts)
        .transpose()?;
    let history = optional_object(entries, "history")?
        .map(decode_history)
        .transpose()?;
    let privacy = optional_object(entries, "privacy")?
        .map(decode_privacy)
        .transpose()?;
    let advanced = optional_object(entries, "advanced")?
        .map(decode_advanced)
        .transpose()?;

    let mut servers = Vec::new();
    if let Some(value) = object_get(entries, "servers") {
        let Some(items) = value.as_array() else {
            return Err(invalid_field("'servers' must be an array"));
        };
        for item in items {
            let Some(server_entries) = item.as_object() else {
                return Err(invalid_field("'servers' entries must be objects"));
            };
            servers.push(decode_server_patch(server_entries)?);
        }
    }

    Ok(ConfigPatch {
        general,
        appearance,
        messages,
        notifications,
        shortcuts,
        history,
        privacy,
        advanced,
        servers,
    })
}

/// Default result cap for UI scrollback searches.
pub const DEFAULT_SEARCH_LIMIT: usize = 200;
/// Default/maximum number of raw log entries returned by `request_raw_log`.
pub const DEFAULT_RAW_LOG_LIMIT: usize = 1000;
/// Default window size for history window requests.
pub const DEFAULT_HISTORY_LIMIT: usize = 50;
/// Default result cap for quick-switcher queries.
pub const DEFAULT_QUICK_SWITCH_LIMIT: usize = 20;

fn required_string(entries: &[(String, JsonValue)], key: &str) -> Result<String, JsonCodecError> {
    match object_get(entries, key) {
        Some(JsonValue::String(value)) => Ok(value.clone()),
        Some(_) => Err(invalid_field(format!("'{key}' must be a string"))),
        None => Err(invalid_field(format!("missing '{key}' field"))),
    }
}

/// Validates an IRC channel name or key coming from untrusted UI JSON.
///
/// Rejects empty/oversized values and any control or whitespace characters so
/// a crafted payload can never inject extra IRC parameters or line breaks.
fn validate_irc_target(value: &str, field: &str) -> Result<String, JsonCodecError> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return Err(invalid_field(format!("'{field}' must not be empty")));
    }
    if trimmed.len() > 256 {
        return Err(invalid_field(format!("'{field}' is too long")));
    }
    if trimmed
        .chars()
        .any(|ch| ch.is_control() || ch.is_whitespace())
    {
        return Err(invalid_field(format!(
            "'{field}' contains whitespace or control characters"
        )));
    }
    Ok(trimmed.to_owned())
}

fn nullable_string(
    entries: &[(String, JsonValue)],
    key: &str,
) -> Result<Option<String>, JsonCodecError> {
    match object_get(entries, key) {
        None | Some(JsonValue::Null) => Ok(None),
        Some(JsonValue::String(value)) => Ok(Some(value.clone())),
        Some(_) => Err(invalid_field(format!("'{key}' must be a string or null"))),
    }
}

fn nullable_bool(
    entries: &[(String, JsonValue)],
    key: &str,
) -> Result<Option<bool>, JsonCodecError> {
    match object_get(entries, key) {
        None | Some(JsonValue::Null) => Ok(None),
        Some(JsonValue::Bool(value)) => Ok(Some(*value)),
        Some(_) => Err(invalid_field(format!("'{key}' must be a boolean"))),
    }
}

fn required_bool(entries: &[(String, JsonValue)], key: &str) -> Result<bool, JsonCodecError> {
    match object_get(entries, key) {
        Some(JsonValue::Bool(value)) => Ok(*value),
        Some(_) => Err(invalid_field(format!("'{key}' must be a boolean"))),
        None => Err(invalid_field(format!("missing '{key}' field"))),
    }
}

fn value_to_u64(value: &JsonValue, key: &str) -> Result<u64, JsonCodecError> {
    match value {
        JsonValue::Number(raw) => raw
            .parse::<u64>()
            .map_err(|_| invalid_field(format!("'{key}' must be a non-negative integer"))),
        JsonValue::String(raw) => raw
            .trim()
            .parse::<u64>()
            .map_err(|_| invalid_field(format!("'{key}' must be a non-negative integer"))),
        _ => Err(invalid_field(format!(
            "'{key}' must be a non-negative integer"
        ))),
    }
}

fn optional_id(entries: &[(String, JsonValue)], key: &str) -> Result<Option<u64>, JsonCodecError> {
    match object_get(entries, key) {
        None | Some(JsonValue::Null) => Ok(None),
        Some(value) => value_to_u64(value, key).map(Some),
    }
}

fn required_u64(entries: &[(String, JsonValue)], key: &str) -> Result<u64, JsonCodecError> {
    match object_get(entries, key) {
        Some(value) => value_to_u64(value, key),
        None => Err(invalid_field(format!("missing '{key}' field"))),
    }
}

fn required_u32(entries: &[(String, JsonValue)], key: &str) -> Result<u32, JsonCodecError> {
    let value = required_u64(entries, key)?;
    u32::try_from(value).map_err(|_| invalid_field(format!("'{key}' is out of range")))
}

fn optional_limit(
    entries: &[(String, JsonValue)],
    key: &str,
    default: usize,
) -> Result<usize, JsonCodecError> {
    match optional_id(entries, key)? {
        None => Ok(default),
        Some(value) => usize::try_from(value)
            .map(|parsed| parsed.clamp(1, 10_000))
            .map_err(|_| invalid_field(format!("'{key}' is out of range"))),
    }
}

/// Decodes an optional search scope, defaulting to channel-only search.
fn optional_search_scope(entries: &[(String, JsonValue)]) -> Result<SearchScope, JsonCodecError> {
    match nullable_string(entries, "scope")? {
        None => Ok(SearchScope::Channel),
        Some(raw) => match raw.trim().to_ascii_lowercase().as_str() {
            "channel" => Ok(SearchScope::Channel),
            "server" => Ok(SearchScope::Server),
            "all" => Ok(SearchScope::All),
            _ => Err(invalid_field(
                "'scope' must be one of 'channel', 'server', or 'all'",
            )),
        },
    }
}

fn command_payload(
    entries: &[(String, JsonValue)],
) -> Result<&[(String, JsonValue)], JsonCodecError> {
    match object_get(entries, "payload") {
        Some(JsonValue::Object(inner)) => Ok(inner),
        Some(JsonValue::Null) | None => Ok(entries),
        Some(_) => Err(invalid_field("'payload' must be a JSON object")),
    }
}

/// Decodes `save_server` payloads: either `{server_id?, config:{...}}` or a
/// flat server patch object. Validates the patch before it reaches the engine.
fn decode_save_server(payload: &[(String, JsonValue)]) -> Result<Command, JsonCodecError> {
    let config_entries = match object_get(payload, "config") {
        Some(JsonValue::Object(inner)) => inner.as_slice(),
        Some(_) => return Err(invalid_field("'config' must be a JSON object")),
        None => payload,
    };
    let patch = decode_server_patch(config_entries)?;
    patch.validate().map_err(invalid_field)?;
    let server_id = match optional_id(payload, "server_id")? {
        None => None,
        Some(raw) => Some(ServerId(
            u32::try_from(raw).map_err(|_| invalid_field("'server_id' is out of range"))?,
        )),
    };
    let server_id = match server_id {
        Some(id) => Some(id),
        None => match optional_id(config_entries, "server_id")? {
            None => None,
            Some(raw) => Some(ServerId(
                u32::try_from(raw).map_err(|_| invalid_field("'server_id' is out of range"))?,
            )),
        },
    };
    Ok(Command::SaveServer {
        server_id,
        patch: Box::new(patch),
    })
}

/// Maximum collapsed sections accepted from a `save_ui_state` frame.
pub const MAX_UI_STATE_SECTIONS: usize = 32;
/// Maximum rail order entries accepted from a `save_ui_state` frame.
pub const MAX_UI_STATE_RAIL: usize = 64;
/// Maximum raw draft length accepted from a `draft_changed` frame (store truncates to 400 B).
const MAX_INCOMING_DRAFT_BYTES: usize = 4096;

/// UI session state command intercepted by the desktop shell (never sent to the engine).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UiStateCommand {
    /// Layout / last-channel update (`save_ui_state`).
    SaveUiState(UiStatePatch),
    /// Per-conversation draft update (`draft_changed`); empty text clears the draft.
    SaveDraft {
        /// Conversation key `server_id:channel_id`.
        conversation: String,
        /// Draft text (sanitized and capped by `irc-store`).
        text: String,
    },
    /// Reset persisted UI layout (panels, sections, rail order, last channel, drafts).
    ResetUiState,
}

fn is_valid_conversation_key(key: &str) -> bool {
    if key.is_empty() || key.len() > 32 {
        return false;
    }
    let Some((server, channel)) = key.split_once(':') else {
        return false;
    };
    if server.is_empty() || channel.is_empty() || channel.contains(':') {
        return false;
    }
    server.len() <= 10
        && server.bytes().all(|b| b.is_ascii_digit())
        && channel.len() <= 20
        && channel.bytes().all(|b| b.is_ascii_digit())
}

/// Decodes a UI session state frame (`save_ui_state` or `draft_changed`).
///
/// These frames are handled by the desktop shell directly and persisted to
/// `state_dir/ui-state.conf`; they are never forwarded to the engine.
///
/// # Errors
///
/// Returns [`JsonCodecError`] on invalid JSON, oversized frames, unsupported
/// command types, wrong field types, or invalid limits.
pub fn decode_ui_state_command(input: &str) -> Result<UiStateCommand, JsonCodecError> {
    validate_json_frame(input)?;
    let value = JsonParser::new(input).parse_document()?;
    let Some(entries) = value.as_object() else {
        return Err(JsonCodecError::InvalidSyntax(
            "command frame must be a JSON object".to_owned(),
        ));
    };
    let Some(JsonValue::String(command_type)) = object_get(entries, "type") else {
        return Err(invalid_field("missing or invalid 'type' field"));
    };
    let lower = command_type.to_ascii_lowercase();
    let payload = command_payload(entries)?;

    match lower.as_str() {
        "save_ui_state" => {
            let sidebar_width = opt_u32(payload, "sidebar_width")?;
            let context_width = opt_u32(payload, "context_width")?;
            let sidebar_collapsed = opt_bool(payload, "sidebar_collapsed")?;
            let context_collapsed = opt_bool(payload, "context_collapsed")?;
            let collapsed_sections = opt_string_array(payload, "collapsed_sections")?;
            if let Some(sections) = &collapsed_sections {
                if sections.len() > MAX_UI_STATE_SECTIONS {
                    return Err(invalid_field(format!(
                        "'collapsed_sections' exceeds {MAX_UI_STATE_SECTIONS} entries"
                    )));
                }
                for section in sections {
                    if section.is_empty()
                        || section.len() > 64
                        || section.chars().any(char::is_control)
                    {
                        return Err(invalid_field(
                            "'collapsed_sections' entries must be short non-control strings",
                        ));
                    }
                }
            }
            let rail_order = opt_string_array(payload, "rail_order")?;
            if let Some(rail) = &rail_order {
                if rail.len() > MAX_UI_STATE_RAIL {
                    return Err(invalid_field(format!(
                        "'rail_order' exceeds {MAX_UI_STATE_RAIL} entries"
                    )));
                }
                for id in rail {
                    if id.is_empty() || id.len() > 128 || id.chars().any(char::is_control) {
                        return Err(invalid_field(
                            "'rail_order' entries must be short non-control strings",
                        ));
                    }
                }
            }
            let last_channel = match object_get(payload, "last_channel") {
                None => None,
                Some(JsonValue::Null) => Some(None),
                Some(JsonValue::Object(channel)) => {
                    let server_id = required_u32(channel, "server_id")?;
                    let channel_id = required_u64(channel, "channel_id")?;
                    Some(Some((ServerId(server_id), ChannelId(channel_id))))
                }
                Some(_) => {
                    return Err(invalid_field(
                        "'last_channel' must be an object with server_id/channel_id or null",
                    ));
                }
            };
            Ok(UiStateCommand::SaveUiState(UiStatePatch {
                sidebar_width,
                context_width,
                sidebar_collapsed,
                context_collapsed,
                collapsed_sections,
                rail_order,
                last_channel,
                emoji_recent: opt_string_array(entries, "emoji_recent")?,
                emoji_favorites: opt_string_array(entries, "emoji_favorites")?,
            }))
        }
        "draft_changed" => {
            let conversation = required_string(payload, "conversation")?;
            if !is_valid_conversation_key(&conversation) {
                return Err(invalid_field(
                    "'conversation' must look like '<server_id>:<channel_id>'",
                ));
            }
            let text = opt_string(payload, "text")?.unwrap_or_default();
            if text.len() > MAX_INCOMING_DRAFT_BYTES {
                return Err(invalid_field("'text' exceeds maximum draft size"));
            }
            Ok(UiStateCommand::SaveDraft { conversation, text })
        }
        "reset_ui_state" => Ok(UiStateCommand::ResetUiState),
        _ => Err(JsonCodecError::UnsupportedCommand(command_type.clone())),
    }
}

/// Decodes a raw UI JSON command frame into a typed [`Command`].
///
/// Supports both the frontend `emit(type, payload)` envelope
/// (`{"type":"send_message","payload":{...}}`) and flat top-level fields.
/// Configuration updates accept `{"type":"update_config","payload":{...patch...}}`
/// or `{"type":"update_config","patch":{...}}`. Purely presentational commands
/// (`cancel_reply`, `layout_changed`) return [`JsonCodecError::IgnoredCommand`]
/// so callers can acknowledge them without forwarding a command to the engine.
/// Leading-slash chat text is routed to [`Command::ExecuteSlashCommand`].
///
/// # Errors
///
/// Returns [`JsonCodecError`] when the frame exceeds [`MAX_JSON_BYTES`],
/// exceeds [`MAX_JSON_DEPTH`], is malformed, targets an unsupported command
/// type, carries a field with the wrong JSON type, or omits a required field.
pub fn decode_command_frame(input: &str) -> Result<Command, JsonCodecError> {
    validate_json_frame(input)?;
    let value = JsonParser::new(input).parse_document()?;
    let Some(entries) = value.as_object() else {
        return Err(JsonCodecError::InvalidSyntax(
            "command frame must be a JSON object".to_owned(),
        ));
    };
    let Some(type_value) = object_get(entries, "type") else {
        return Err(invalid_field("missing 'type' field"));
    };
    let JsonValue::String(command_type) = type_value else {
        return Err(invalid_field("'type' must be a string"));
    };
    let lower = command_type.to_ascii_lowercase();
    if lower == "update_config" {
        let patch_value = if let Some(value) = object_get(entries, "patch") {
            value
        } else if let Some(value) = object_get(entries, "payload") {
            value
        } else {
            return Err(invalid_field("missing 'patch' object"));
        };
        let Some(patch_entries) = patch_value.as_object() else {
            return Err(invalid_field("'patch' must be a JSON object"));
        };
        let patch = decode_patch(patch_entries)?;
        return Ok(Command::UpdateConfig {
            patch: Box::new(patch),
        });
    }

    let payload = command_payload(entries)?;
    match lower.as_str() {
        "send_message" => {
            let text = required_string(payload, "text")?;
            if text.trim().is_empty() {
                return Err(invalid_field("'text' must not be empty"));
            }
            let server_id = ServerId(required_u32(payload, "server_id")?);
            if text.starts_with('/') {
                Ok(Command::ExecuteSlashCommand {
                    server_id,
                    channel_id: optional_id(payload, "channel_id")?.map(ChannelId),
                    raw_input: text,
                })
            } else {
                let channel_id = ChannelId(required_u64(payload, "channel_id")?);
                let reply_to = nullable_string(payload, "reply_to")?;
                Ok(Command::SendMessage {
                    server_id,
                    channel_id,
                    text,
                    reply_to,
                })
            }
        }
        "select_channel" => Ok(Command::SetActiveChannel {
            server_id: ServerId(required_u32(payload, "server_id")?),
            channel_id: ChannelId(required_u64(payload, "channel_id")?),
        }),
        "select_server" | "connect_server" => Ok(Command::ConnectServer {
            server_id: ServerId(required_u32(payload, "server_id")?),
        }),
        "disconnect_server" => Ok(Command::DisconnectServer {
            server_id: ServerId(required_u32(payload, "server_id")?),
            reason: nullable_string(payload, "reason")?,
        }),
        "open_dm" => {
            let server_id = ServerId(required_u32(payload, "server_id")?);
            let nick = required_string(payload, "nick")?;
            if nick.trim().is_empty() {
                return Err(invalid_field("'nick' must not be empty"));
            }
            Ok(Command::JoinChannel {
                server_id,
                name: nick,
                key: None,
            })
        }
        "join_channel" => {
            let server_id = ServerId(required_u32(payload, "server_id")?);
            // Accept both `name` (canonical link payload) and `channel` (alias);
            // `name` wins when both are present.
            let raw_name = match object_get(payload, "name") {
                Some(JsonValue::String(value)) => value.clone(),
                Some(_) => return Err(invalid_field("'name' must be a string")),
                None => match object_get(payload, "channel") {
                    Some(JsonValue::String(value)) => value.clone(),
                    Some(_) => return Err(invalid_field("'channel' must be a string")),
                    None => {
                        return Err(invalid_field(
                            "missing 'name' (or 'channel') field for join_channel",
                        ));
                    }
                },
            };
            let name = validate_irc_target(&raw_name, "name")?;
            let key = match nullable_string(payload, "key")? {
                None => None,
                Some(raw_key) => {
                    let trimmed = raw_key.trim();
                    if trimmed.is_empty() {
                        None
                    } else {
                        Some(validate_irc_target(trimmed, "key")?)
                    }
                }
            };
            Ok(Command::JoinChannel {
                server_id,
                name,
                key,
            })
        }
        "open_thread" => Ok(Command::OpenThread {
            request_id: optional_id(payload, "request_id")?.unwrap_or(0),
            server_id: ServerId(required_u32(payload, "server_id")?),
            channel_id: ChannelId(required_u64(payload, "channel_id")?),
            msg_id: MsgId(required_u64(payload, "msg_id")?),
        }),
        "channel_search" => {
            let scope = optional_search_scope(payload)?;
            let channel_id = match optional_id(payload, "channel_id")? {
                Some(id) => ChannelId(id),
                None if scope == SearchScope::Channel => {
                    return Err(invalid_field("missing 'channel_id' field"));
                }
                None => ChannelId(0),
            };
            Ok(Command::SearchChannel {
                request_id: optional_id(payload, "request_id")?.unwrap_or(0),
                server_id: ServerId(required_u32(payload, "server_id")?),
                channel_id,
                scope,
                query: required_string(payload, "query")?,
                limit: optional_limit(payload, "limit", DEFAULT_SEARCH_LIMIT)?,
            })
        }
        "typing" => {
            let active = required_bool(payload, "active")?;
            Ok(Command::SendTyping {
                server_id: ServerId(required_u32(payload, "server_id")?),
                channel_id: ChannelId(required_u64(payload, "channel_id")?),
                state: if active {
                    TypingState::Active
                } else {
                    TypingState::Done
                },
            })
        }
        "jump_to_message" | "request_history_window" => {
            let anchor = optional_id(payload, "message_id")?
                .or(optional_id(payload, "anchor")?)
                .filter(|id| *id != 0)
                .map(MsgId);
            Ok(Command::RequestHistoryWindow {
                server_id: ServerId(required_u32(payload, "server_id")?),
                channel_id: ChannelId(required_u64(payload, "channel_id")?),
                anchor,
                limit: optional_limit(payload, "limit", DEFAULT_HISTORY_LIMIT)?,
            })
        }
        "quick_switch_query" => Ok(Command::QuickSwitchQuery {
            query: required_string(payload, "query")?,
            limit: optional_limit(payload, "limit", DEFAULT_QUICK_SWITCH_LIMIT)?,
        }),
        "mark_read" => Ok(Command::MarkRead {
            server_id: ServerId(required_u32(payload, "server_id")?),
            channel_id: ChannelId(required_u64(payload, "channel_id")?),
            up_to: MsgId(required_u64(payload, "up_to")?),
        }),
        "toggle_favorite" => Ok(Command::ToggleFavorite {
            server_id: ServerId(required_u32(payload, "server_id")?),
            channel_id: ChannelId(required_u64(payload, "channel_id")?),
            favorite: nullable_bool(payload, "favorite")?,
        }),
        "toggle_mute" => Ok(Command::ToggleMute {
            server_id: ServerId(required_u32(payload, "server_id")?),
            channel_id: ChannelId(required_u64(payload, "channel_id")?),
            muted: nullable_bool(payload, "muted")?,
        }),
        "list_channels" => {
            let server_id = ServerId(required_u32(payload, "server_id")?);
            let filter = match nullable_string(payload, "filter")? {
                None => None,
                Some(raw) => {
                    let trimmed = raw.trim();
                    if trimmed.is_empty() {
                        None
                    } else {
                        Some(validate_irc_target(trimmed, "filter")?)
                    }
                }
            };
            Ok(Command::ListChannels { server_id, filter })
        }
        "part_channel" => Ok(Command::PartChannel {
            server_id: ServerId(required_u32(payload, "server_id")?),
            channel_id: ChannelId(required_u64(payload, "channel_id")?),
            reason: nullable_string(payload, "reason")?,
        }),
        "export_channel" => {
            let server_id = ServerId(required_u32(payload, "server_id")?);
            let channel_id = ChannelId(required_u64(payload, "channel_id")?);
            let format_raw = match object_get(payload, "format") {
                None | Some(JsonValue::Null) => "txt",
                Some(JsonValue::String(value)) => value.as_str(),
                Some(_) => return Err(invalid_field("'format' must be a string")),
            };
            let format = ExportFormat::parse(format_raw)
                .ok_or_else(|| invalid_field("'format' must be one of: txt, json, markdown"))?;
            Ok(Command::ExportChannel {
                server_id,
                channel_id,
                format,
            })
        }
        "request_raw_log" => {
            let request_id = optional_id(payload, "request_id")?.unwrap_or(0);
            let server_id = match optional_id(payload, "server_id")? {
                None => None,
                Some(value) => {
                    let id = u32::try_from(value)
                        .map_err(|_| invalid_field("'server_id' is out of range"))?;
                    Some(ServerId(id))
                }
            };
            let direction = match nullable_string(payload, "direction")? {
                None => None,
                Some(raw) => match raw.trim().to_ascii_lowercase().as_str() {
                    "" | "all" | "any" => None,
                    "in" | "inbound" => Some(RawLogDirection::In),
                    "out" | "outbound" => Some(RawLogDirection::Out),
                    _ => {
                        return Err(invalid_field(
                            "'direction' must be one of 'in', 'out', or 'all'",
                        ));
                    }
                },
            };
            let raw_command = match nullable_string(payload, "command")? {
                Some(value) => Some(value),
                None => nullable_string(payload, "filter")?,
            };
            let command = match raw_command {
                None => None,
                Some(value) => {
                    let trimmed = value.trim();
                    if trimmed.is_empty() {
                        None
                    } else {
                        if trimmed.len() > 64
                            || trimmed
                                .chars()
                                .any(|ch| ch.is_control() || ch.is_whitespace())
                        {
                            return Err(invalid_field(
                                "'command' must be a short single token without control characters",
                            ));
                        }
                        Some(trimmed.to_ascii_uppercase())
                    }
                }
            };
            let limit =
                optional_limit(payload, "limit", DEFAULT_RAW_LOG_LIMIT)?.min(DEFAULT_RAW_LOG_LIMIT);
            Ok(Command::RequestRawLog {
                request_id,
                server_id,
                direction,
                command,
                limit: Some(limit),
            })
        }
        "save_server" => decode_save_server(payload),
        "clear_history" => Ok(Command::ClearHistory),
        "cancel_reply" | "layout_changed" | "open_join_dialog" | "save_ui_state"
        | "draft_changed" | "reset_ui_state" => {
            Err(JsonCodecError::IgnoredCommand(command_type.clone()))
        }
        "quit" | "closewindow" | "close_window" => Ok(Command::Shutdown),
        _ => Err(JsonCodecError::UnsupportedCommand(command_type.clone())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use irc_core::{
        CaseMapping, ChannelId, ChannelSummary, DeliveryState, MsgId, NickKey, QuickSwitchItem,
        SearchHit, ServerId, UiServerProfile,
    };
    use irc_format::{Rgb, SpanKind, TextSpan, TextStyle, ThemeId, parse_formatted};

    fn make_message(id: u64, sender: &str, text: &str) -> ChatMessageView {
        ChatMessageView {
            id: MsgId(id),
            server_msgid: None,
            timestamp_ms: 1_700_000_000_000 + id,
            sender: sender.to_owned(),
            sender_key: NickKey::normalize(sender, CaseMapping::Rfc1459),
            sender_prefix: None,
            coalesced: false,
            kind: MessageKind::Chat,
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

    fn count_occurrences(haystack: &str, needle: &str) -> usize {
        haystack.matches(needle).count()
    }

    fn extract_ids(frame: &str) -> Vec<u64> {
        let needle = "\"id\":";
        let bytes = frame.as_bytes();
        let mut ids = Vec::new();
        let mut idx = 0usize;
        while let Some(found) = frame[idx..].find(needle) {
            let start = idx + found + needle.len();
            let mut end = start;
            while end < bytes.len() && bytes[end].is_ascii_digit() {
                end += 1;
            }
            if end > start {
                if let Ok(id) = frame[start..end].parse::<u64>() {
                    ids.push(id);
                }
            }
            idx = end.max(start);
        }
        ids
    }

    #[test]
    fn escapes_special_and_line_separator_chars() {
        let escaped = escape_json_string("a\"b\\c\n\r\t\u{0001}\u{2028}\u{2029}");
        assert_eq!(escaped, "\"a\\\"b\\\\c\\n\\r\\t\\u0001\\u2028\\u2029\"");
    }

    #[test]
    fn encodes_empty_and_populated_event_batch() {
        let empty = encode_event_batch(&EventBatch::default());
        assert_eq!(empty, "{\"events\":[]}");

        let batch = EventBatch {
            events: vec![
                Event::QuickSwitchResults {
                    items: vec![QuickSwitchItem {
                        server_id: ServerId(1),
                        channel_id: ChannelId(42),
                        kind: irc_core::QuickSwitchKind::Channel,
                        label: "#rust-pl".to_owned(),
                        server_name: "Libera".to_owned(),
                        score: 99,
                    }],
                },
                Event::UserFriendlyNotice {
                    server_id: Some(ServerId(1)),
                    severity: NoticeSeverity::Warning,
                    title: "Nick taken".to_owned(),
                    body: "Try \"alice_\"".to_owned(),
                    action: Some(SuggestedAction::UseAlternateNick("alice_".to_owned())),
                    notice_code: Some("nick_in_use".to_owned()),
                },
            ],
        };
        let encoded = encode_event_batch(&batch);
        assert!(encoded.contains("\"type\":\"quick_switch_results\""));
        assert!(encoded.contains("\"#rust-pl\""));
        assert!(encoded.contains("\"kind\":\"channel\""));
        assert!(encoded.contains("\"server_name\":\"Libera\""));
        assert!(encoded.contains("\"Try \\\"alice_\\\"\""));
        assert!(encoded.contains("\"type\":\"use_alternate_nick\""));
        assert!(encoded.contains("\"notice_code\":\"nick_in_use\""));
        assert_eq!(validate_json_frame(&encoded), Ok(()));
    }

    #[test]
    fn encodes_reconnecting_state_and_notice_actions() {
        let batch = EventBatch {
            events: vec![
                Event::ServerStateChanged {
                    server_id: ServerId(2),
                    state: ConnectionState::Reconnecting {
                        attempt: 3,
                        next_retry_ms: 4000,
                        last_error: DisconnectReason::PingTimeout,
                    },
                },
                Event::UserFriendlyNotice {
                    server_id: Some(ServerId(2)),
                    severity: NoticeSeverity::Error,
                    title: "SASL authentication failed".to_owned(),
                    body: "Update credentials".to_owned(),
                    action: Some(SuggestedAction::EditCredentials(ServerId(2))),
                    notice_code: Some("sasl_failed".to_owned()),
                },
                Event::UserFriendlyNotice {
                    server_id: Some(ServerId(2)),
                    severity: NoticeSeverity::Warning,
                    title: "Connection lost".to_owned(),
                    body: "Reconnect now".to_owned(),
                    action: Some(SuggestedAction::ReconnectNow(ServerId(2))),
                    notice_code: None,
                },
            ],
        };
        let encoded = encode_event_batch(&batch);
        assert_eq!(validate_json_frame(&encoded), Ok(()));
        assert!(encoded.contains(
            "{\"type\":\"server_state_changed\",\"server_id\":2,\"state\":{\"state\":\"reconnecting\",\"attempt\":3,\"next_retry_ms\":4000,\"last_error\":{\"type\":\"ping_timeout\"}}}"
        ));
        assert!(encoded.contains("{\"type\":\"edit_credentials\",\"server_id\":2}"));
        assert!(encoded.contains("{\"type\":\"reconnect_now\",\"server_id\":2}"));
        assert!(encoded.contains("\"notice_code\":\"sasl_failed\""));
        assert!(encoded.contains("\"notice_code\":null"));
    }

    #[test]
    fn rejects_oversized_and_deeply_nested_frames() {
        let huge = "a".repeat(MAX_JSON_BYTES + 1);
        assert!(matches!(
            validate_json_frame(&huge),
            Err(JsonCodecError::InputTooLarge { .. })
        ));

        let deep = format!(
            "{}{}",
            "[".repeat(MAX_JSON_DEPTH + 1),
            "]".repeat(MAX_JSON_DEPTH + 1)
        );
        assert_eq!(
            validate_json_frame(&deep),
            Err(JsonCodecError::DepthExceeded {
                limit: MAX_JSON_DEPTH
            })
        );
    }

    #[test]
    fn rejects_malformed_brackets_and_strings() {
        assert!(validate_json_frame("").is_err());
        assert!(validate_json_frame("{\"a\":[}]}").is_err());
        assert!(validate_json_frame("{\"unterminated").is_err());
    }

    #[test]
    fn encodes_full_message_payload_with_flat_spans() {
        let msg = ChatMessageView {
            id: MsgId(7),
            server_msgid: Some("srv-7".to_owned()),
            timestamp_ms: 1_700_000_000_007,
            sender: "Alice".to_owned(),
            sender_key: NickKey::normalize("Alice", CaseMapping::Rfc1459),
            sender_prefix: Some('@'),
            coalesced: true,
            kind: MessageKind::Action,
            system_event: None,
            system_detail: None,
            spans: vec![
                TextSpan {
                    kind: SpanKind::Text,
                    text: "waves".to_owned(),
                    style: TextStyle {
                        bold: true,
                        italic: true,
                        underline: true,
                        strikethrough: true,
                        monospace: true,
                        fg: Some(Rgb::new(0xFF, 0x00, 0x00)),
                        bg: Some(Rgb::new(0x01, 0x02, 0x03)),
                    },
                },
                TextSpan {
                    kind: SpanKind::Url,
                    text: "https://example.org/rust".to_owned(),
                    style: TextStyle::default(),
                },
                TextSpan {
                    kind: SpanKind::Url,
                    text: "javascript:alert(1)".to_owned(),
                    style: TextStyle::default(),
                },
            ],
            reply_to: Some("parent-1".to_owned()),
            avatar_data_uri: Some("data:image/svg+xml;utf8,<svg/>".to_owned()),
            nick_color_hex: Some("#7AA8FF".to_owned()),
            delivery: None,
        };
        let batch = EventBatch {
            events: vec![Event::MessagesAppended {
                server_id: ServerId(1),
                channel_id: ChannelId(42),
                messages: vec![msg],
                unread_delta: 2,
                mention_delta: 1,
            }],
        };
        let encoded = encode_event_batch(&batch);
        assert_eq!(validate_json_frame(&encoded), Ok(()));
        assert!(encoded.contains("\"type\":\"messages_appended\""));
        assert!(encoded.contains("\"server_id\":1,\"channel_id\":42,\"count\":1"));
        assert!(encoded.contains("\"unread_delta\":2,\"mention_delta\":1"));
        assert!(encoded.contains("\"messages\":[{"));
        assert!(encoded.contains("\"id\":7,\"server_msgid\":\"srv-7\""));
        assert!(encoded.contains("\"timestamp_ms\":1700000000007"));
        assert!(encoded.contains("\"sender\":\"Alice\",\"sender_key\":\"alice\""));
        assert!(encoded.contains("\"coalesced\":true,\"kind\":\"action\""));
        assert!(encoded.contains("\"reply_to\":\"parent-1\""));
        assert!(encoded.contains("\"avatar_data_uri\":\"data:image/svg+xml;utf8,<svg/>\""));
        assert!(encoded.contains("\"nick_color\":\"#7AA8FF\""));
        assert!(encoded.contains("\"sender_prefix\":\"@\""));
        assert!(encoded.contains("\"kind\":\"text\",\"text\":\"waves\""));
        assert!(encoded.contains("\"bold\":true,\"italic\":true,\"underline\":true,\"strikethrough\":true,\"monospace\":true"));
        assert!(encoded.contains("\"fg\":\"#ff0000\",\"bg\":\"#010203\""));
        assert!(encoded.contains("\"url\":\"https://example.org/rust\""));
        // Unsafe URL kind must not emit a clickable `url` field.
        assert!(encoded.contains("\"text\":\"javascript:alert(1)\""));
        assert!(!encoded.contains("\"url\":\"javascript:"));
        // Flat span shape: no nested `style` object expected by chat.js.
        assert!(!encoded.contains("\"style\":"));
    }

    #[test]
    fn encodes_system_event_code_and_detail_in_appended_and_history_frames() {
        let mut msg = make_message(11, "op", "op kicked bob from #rust (spam)");
        msg.kind = MessageKind::System;
        msg.system_event = Some(irc_core::SystemEventKind::Kick);
        msg.system_detail = Some("spam".to_owned());
        let appended = EventBatch {
            events: vec![Event::MessagesAppended {
                server_id: ServerId(1),
                channel_id: ChannelId(42),
                messages: vec![msg.clone()],
                unread_delta: 0,
                mention_delta: 0,
            }],
        };
        let encoded = encode_event_batch(&appended);
        assert_eq!(validate_json_frame(&encoded), Ok(()));
        assert!(encoded.contains("\"kind\":\"system\""));
        assert!(encoded.contains("\"system_event\":\"kick\""));
        assert!(encoded.contains("\"system_detail\":\"spam\""));

        let history = EventBatch {
            events: vec![Event::HistoryWindowLoaded {
                server_id: ServerId(1),
                channel_id: ChannelId(42),
                messages: vec![msg],
                has_more_before: false,
                read_marker: None,
            }],
        };
        let encoded_history = encode_event_batch(&history);
        assert_eq!(validate_json_frame(&encoded_history), Ok(()));
        assert!(encoded_history.contains("\"type\":\"history_window_loaded\""));
        assert!(encoded_history.contains("\"system_event\":\"kick\""));
        assert!(encoded_history.contains("\"system_detail\":\"spam\""));

        let plain = make_message(12, "alice", "hello");
        let plain_batch = EventBatch {
            events: vec![Event::MessagesAppended {
                server_id: ServerId(1),
                channel_id: ChannelId(42),
                messages: vec![plain],
                unread_delta: 0,
                mention_delta: 0,
            }],
        };
        let encoded_plain = encode_event_batch(&plain_batch);
        assert!(encoded_plain.contains("\"system_event\":null"));
        assert!(encoded_plain.contains("\"system_detail\":null"));
    }

    #[test]
    fn mirc_formatted_message_uses_render_text_spans_shape() {
        let spans = parse_formatted(
            "\x0304red text \x02bold\x02 https://example.org/a",
            ThemeId::ModernDark,
        )
        .expect("parse formatted");
        let mut msg = make_message(9, "alice", "");
        msg.spans = spans;
        let batch = EventBatch {
            events: vec![Event::MessagesAppended {
                server_id: ServerId(1),
                channel_id: ChannelId(42),
                messages: vec![msg],
                unread_delta: 0,
                mention_delta: 0,
            }],
        };
        let frame = encode_event_batch_chunked(&batch);
        assert_eq!(frame.len(), 1);
        let json = &frame[0];
        assert_eq!(validate_json_frame(json), Ok(()));
        assert!(json.contains("\"kind\":\"text\",\"text\":\"red text \""));
        assert!(json.contains("\"fg\":\"#"));
        assert!(json.contains("\"bold\":true"));
        assert!(json.contains(
            "\"kind\":\"url\",\"text\":\"https://example.org/a\",\"url\":\"https://example.org/a\""
        ));
        // Every span object must expose flat `text`/`bold` fields.
        let span_count = count_occurrences(json, "\"kind\":\"text\"")
            + count_occurrences(json, "\"kind\":\"url\"");
        assert!(span_count >= 2);
        assert_eq!(count_occurrences(json, "\"bold\":"), span_count);
    }

    #[test]
    fn rejects_unsafe_avatar_and_invalid_nick_color() {
        let mut msg = make_message(1, "bob", "hi");
        msg.avatar_data_uri = Some("https://evil.invalid/a.svg".to_owned());
        msg.nick_color_hex = Some("red".to_owned());
        let batch = EventBatch {
            events: vec![Event::MessagesAppended {
                server_id: ServerId(1),
                channel_id: ChannelId(2),
                messages: vec![msg],
                unread_delta: 0,
                mention_delta: 0,
            }],
        };
        let frame = encode_event_batch_chunked(&batch);
        assert!(frame[0].contains("\"avatar_data_uri\":null"));
        assert!(frame[0].contains("\"nick_color\":null"));
    }

    #[test]
    fn encodes_topic_members_and_search_payloads() {
        let batch = EventBatch {
            events: vec![
                Event::TopicChanged {
                    server_id: ServerId(1),
                    channel_id: ChannelId(42),
                    topic_spans: vec![
                        TextSpan {
                            kind: SpanKind::Text,
                            text: "Welcome to ".to_owned(),
                            style: TextStyle::default(),
                        },
                        TextSpan {
                            kind: SpanKind::Url,
                            text: "https://example.org/rules".to_owned(),
                            style: TextStyle::default(),
                        },
                    ],
                    set_by: Some("alice".to_owned()),
                },
                Event::MembersDelta {
                    server_id: ServerId(1),
                    channel_id: ChannelId(42),
                    added: vec![MemberView {
                        key: NickKey::normalize("Alice", CaseMapping::Rfc1459),
                        nick: "Alice".to_owned(),
                        highest_prefix: Some('@'),
                        is_away: false,
                    }],
                    removed: vec![NickKey::normalize("Bob", CaseMapping::Rfc1459)],
                    updated: vec![MemberView {
                        key: NickKey::normalize("Carol", CaseMapping::Rfc1459),
                        nick: "Carol".to_owned(),
                        highest_prefix: None,
                        is_away: true,
                    }],
                },
                Event::SearchResults {
                    request_id: 77,
                    hits: vec![SearchHit {
                        msg_id: MsgId(5),
                        match_start: 4,
                        match_end: 8,
                        snippet_match_start: 0,
                        snippet_match_end: 4,
                        snippet: "rust rocks".to_owned(),
                        sender: "alice".to_owned(),
                        timestamp_ms: 1_700_000_000_000,
                        server_id: Some(ServerId(1)),
                        channel_id: Some(ChannelId(42)),
                        channel_name: Some("#rust".to_owned()),
                    }],
                },
            ],
        };
        let frames = encode_event_batch_chunked(&batch);
        for frame in &frames {
            assert_eq!(validate_json_frame(frame), Ok(()));
        }
        let joined = frames.join("\n");
        assert!(joined.contains("\"type\":\"topic_changed\""));
        assert!(joined.contains("\"topic_spans\":[{"));
        assert!(joined.contains("\"text\":\"Welcome to \""));
        assert!(joined.contains("\"url\":\"https://example.org/rules\""));
        assert!(joined.contains("\"set_by\":\"alice\""));
        assert!(joined.contains("\"type\":\"members_delta\""));
        assert!(joined.contains("\"added\":[{\"key\":\"alice\",\"nick\":\"Alice\",\"highest_prefix\":\"@\",\"is_away\":false}]"));
        assert!(joined.contains("\"updated\":[{\"key\":\"carol\",\"nick\":\"Carol\",\"highest_prefix\":null,\"is_away\":true}]"));
        assert!(joined.contains("\"removed\":[\"bob\"]"));
        assert!(joined.contains("\"type\":\"search_results\""));
        assert!(joined.contains("\"request_id\":77"));
        assert!(joined.contains(
            "\"hits\":[{\"msg_id\":5,\"match_start\":4,\"match_end\":8,\"snippet_match_start\":0,\"snippet_match_end\":4,\"snippet\":\"rust rocks\",\"sender\":\"alice\",\"timestamp_ms\":1700000000000,\"server_id\":1,\"channel_id\":42,\"channel_name\":\"#rust\"}]"
        ));
    }

    #[test]
    fn escapes_utf8_emoji_rtl_quotes_backslashes_and_control_tags() {
        let text = "👨‍👩‍👧‍👦 مرحبا \"quoted\" \\ slash\nline\rcarriage\t\u{2028}sep";
        let mut msg = make_message(1, "alice", text);
        msg.spans.push(TextSpan {
            kind: SpanKind::Channel,
            text: "#rust-pl".to_owned(),
            style: TextStyle::default(),
        });
        msg.server_msgid = Some("tag-\r\n-injection".to_owned());
        let batch = EventBatch {
            events: vec![Event::MessagesAppended {
                server_id: ServerId(1),
                channel_id: ChannelId(42),
                messages: vec![msg],
                unread_delta: 0,
                mention_delta: 0,
            }],
        };
        let frames = encode_event_batch_chunked(&batch);
        assert_eq!(frames.len(), 1);
        let json = &frames[0];
        assert_eq!(validate_json_frame(json), Ok(()));
        assert!(json.contains("👨‍👩‍👧‍👦"));
        assert!(json.contains("مرحبا"));
        assert!(json.contains("\\\"quoted\\\""));
        assert!(json.contains("\\\\ slash"));
        assert!(json.contains("\\nline\\rcarriage\\t\\u2028sep"));
        assert!(json.contains("\"server_msgid\":\"tag-\\r\\n-injection\""));
        assert!(json.contains("\"kind\":\"channel\",\"text\":\"#rust-pl\""));
    }

    #[test]
    fn chunks_messages_at_50_boundary() {
        let make_batch = |count: u64| EventBatch {
            events: vec![Event::MessagesAppended {
                server_id: ServerId(1),
                channel_id: ChannelId(42),
                messages: (1..=count)
                    .map(|i| make_message(i, "alice", "hello"))
                    .collect(),
                unread_delta: 3,
                mention_delta: 2,
            }],
        };

        let frames_50 = encode_event_batch_chunked(&make_batch(50));
        assert_eq!(frames_50.len(), 1);
        assert!(frames_50[0].contains("\"count\":50"));
        assert!(frames_50[0].contains("\"unread_delta\":3,\"mention_delta\":2"));
        assert_eq!(validate_json_frame(&frames_50[0]), Ok(()));

        let frames_51 = encode_event_batch_chunked(&make_batch(51));
        assert_eq!(frames_51.len(), 2);
        assert!(frames_51[0].contains("\"count\":50"));
        assert!(frames_51[0].contains("\"unread_delta\":3,\"mention_delta\":2"));
        assert!(!frames_51[0].contains("\"has_more_before\""));
        assert!(frames_51[1].contains("\"count\":1"));
        assert!(!frames_51[1].contains("\"unread_delta\""));
        assert!(!frames_51[1].contains("\"mention_delta\""));
        for frame in &frames_51 {
            assert_eq!(validate_json_frame(frame), Ok(()));
            assert!(frame.len() <= MAX_ENCODED_FRAME_BYTES);
        }
        let mut all_ids = Vec::new();
        for frame in &frames_51 {
            all_ids.extend(extract_ids(frame));
        }
        assert_eq!(all_ids, (1..=51).collect::<Vec<_>>());
    }

    #[test]
    fn chunks_history_window_and_flags_only_last() {
        let batch = EventBatch {
            events: vec![Event::HistoryWindowLoaded {
                server_id: ServerId(1),
                channel_id: ChannelId(42),
                messages: (1..=51)
                    .map(|i| make_message(i, "alice", "history"))
                    .collect(),
                has_more_before: true,
                read_marker: Some(MsgId(7)),
            }],
        };
        let frames = encode_event_batch_chunked(&batch);
        assert_eq!(frames.len(), 2);
        assert!(!frames[0].contains("\"has_more_before\""));
        assert!(frames[1].contains("\"has_more_before\":true"));
        for frame in &frames {
            assert!(frame.contains("\"read_marker\":7"));
            assert_eq!(validate_json_frame(frame), Ok(()));
        }
        let no_marker = EventBatch {
            events: vec![Event::HistoryWindowLoaded {
                server_id: ServerId(1),
                channel_id: ChannelId(42),
                messages: Vec::new(),
                has_more_before: false,
                read_marker: None,
            }],
        };
        let encoded = encode_event_batch(&no_marker);
        assert!(encoded.contains("\"read_marker\":null"));
        assert!(encoded.contains("\"has_more_before\":false"));
    }

    #[test]
    fn chunks_members_at_256_boundary() {
        let make_batch = |count: usize| {
            let added: Vec<MemberView> = (0..count)
                .map(|i| {
                    let nick = format!("user{i}");
                    MemberView {
                        key: NickKey::normalize(&nick, CaseMapping::Rfc1459),
                        nick,
                        highest_prefix: Some('+'),
                        is_away: false,
                    }
                })
                .collect();
            EventBatch {
                events: vec![Event::MembersDelta {
                    server_id: ServerId(1),
                    channel_id: ChannelId(42),
                    added,
                    removed: Vec::new(),
                    updated: Vec::new(),
                }],
            }
        };

        let frames_256 = encode_event_batch_chunked(&make_batch(256));
        assert_eq!(frames_256.len(), 1);
        assert_eq!(count_occurrences(&frames_256[0], "\"key\":"), 256);
        assert_eq!(validate_json_frame(&frames_256[0]), Ok(()));

        let frames_257 = encode_event_batch_chunked(&make_batch(257));
        assert_eq!(frames_257.len(), 2);
        assert_eq!(count_occurrences(&frames_257[0], "\"key\":"), 256);
        assert_eq!(count_occurrences(&frames_257[1], "\"key\":"), 1);
        for frame in &frames_257 {
            assert_eq!(validate_json_frame(frame), Ok(()));
            assert!(frame.len() <= MAX_ENCODED_FRAME_BYTES);
        }
    }

    #[test]
    fn chunks_search_hits_at_200_boundary_repeating_request_id() {
        let make_batch = |count: usize| EventBatch {
            events: vec![Event::SearchResults {
                request_id: 9,
                hits: (0..count)
                    .map(|i| SearchHit {
                        msg_id: MsgId(i as u64 + 1),
                        match_start: 0,
                        match_end: 4,
                        snippet_match_start: 0,
                        snippet_match_end: 4,
                        snippet: "rust".to_owned(),
                        sender: "alice".to_owned(),
                        timestamp_ms: 0,
                        server_id: None,
                        channel_id: None,
                        channel_name: None,
                    })
                    .collect(),
            }],
        };

        let frames_200 = encode_event_batch_chunked(&make_batch(200));
        assert_eq!(frames_200.len(), 1);
        assert_eq!(count_occurrences(&frames_200[0], "\"snippet\":"), 200);
        assert_eq!(validate_json_frame(&frames_200[0]), Ok(()));

        let frames_201 = encode_event_batch_chunked(&make_batch(201));
        assert_eq!(frames_201.len(), 2);
        for frame in &frames_201 {
            assert!(frame.contains("\"request_id\":9"));
            assert_eq!(validate_json_frame(frame), Ok(()));
            assert!(frame.len() <= MAX_ENCODED_FRAME_BYTES);
        }
        assert_eq!(count_occurrences(&frames_201[0], "\"snippet\":"), 200);
        assert_eq!(count_occurrences(&frames_201[1], "\"snippet\":"), 1);
    }

    #[test]
    fn chunks_10k_messages_preserving_order_and_frame_limits() {
        let messages: Vec<ChatMessageView> = (0..10_000u64)
            .map(|i| make_message(i, "alice", "hello world"))
            .collect();
        let batch = EventBatch {
            events: vec![Event::MessagesAppended {
                server_id: ServerId(1),
                channel_id: ChannelId(42),
                messages,
                unread_delta: 1,
                mention_delta: 0,
            }],
        };
        let frames = encode_event_batch_chunked(&batch);
        assert_eq!(frames.len(), 200);
        let mut ids = Vec::with_capacity(10_000);
        for frame in &frames {
            assert_eq!(validate_json_frame(frame), Ok(()));
            assert!(frame.len() <= MAX_ENCODED_FRAME_BYTES);
            ids.extend(extract_ids(frame));
        }
        assert_eq!(ids, (0..10_000u64).collect::<Vec<_>>());
    }

    #[test]
    fn splits_oversized_single_message_spans_within_frame_limit() {
        // 100k quote chars expand to ~200k JSON bytes, forcing fragmenting.
        let huge_text = "\"".repeat(100_000);
        let mut msg = make_message(1, "alice", &huge_text);
        msg.spans.push(TextSpan {
            kind: SpanKind::Text,
            text: "tail".to_owned(),
            style: TextStyle::default(),
        });
        let batch = EventBatch {
            events: vec![Event::MessagesAppended {
                server_id: ServerId(1),
                channel_id: ChannelId(42),
                messages: vec![msg],
                unread_delta: 1,
                mention_delta: 0,
            }],
        };
        let frames = encode_event_batch_chunked(&batch);
        assert!(frames.len() >= 3);
        for frame in &frames {
            assert_eq!(validate_json_frame(frame), Ok(()));
            assert!(frame.len() <= MAX_ENCODED_FRAME_BYTES);
            assert!(frame.contains("\"type\":\"messages_appended\""));
        }
        assert!(frames[0].contains("\"unread_delta\":1"));
        assert!(!frames[1].contains("\"unread_delta\""));
    }

    #[test]
    fn chunked_empty_batch_matches_single_frame() {
        let frames = encode_event_batch_chunked(&EventBatch::default());
        assert_eq!(frames, vec!["{\"events\":[]}".to_owned()]);
    }

    #[test]
    fn encodes_server_network_status_and_snapshot_accent_colors() {
        let batch = EventBatch {
            events: vec![
                Event::ServerNetworkStatus {
                    server_id: ServerId(3),
                    rtt_ms: Some(42),
                    tls_enabled: true,
                },
                Event::ServerNetworkStatus {
                    server_id: ServerId(4),
                    rtt_ms: None,
                    tls_enabled: false,
                },
            ],
        };
        let encoded = encode_event_batch(&batch);
        assert_eq!(validate_json_frame(&encoded), Ok(()));
        assert!(encoded.contains(
            "{\"type\":\"server_network_status\",\"server_id\":3,\"rtt_ms\":42,\"tls_enabled\":true}"
        ));
        assert!(encoded.contains(
            "{\"type\":\"server_network_status\",\"server_id\":4,\"rtt_ms\":null,\"tls_enabled\":false}"
        ));

        let snapshot = EventBatch {
            events: vec![Event::UiConfigSnapshot {
                theme: "dark".to_owned(),
                language: "pl".to_owned(),
                density: "cozy".to_owned(),
                font_scale: 1.0,
                servers: vec![UiServerProfile {
                    server_id: ServerId(1),
                    profile_id: "libera".to_owned(),
                    name: "Libera.Chat".to_owned(),
                    host: "irc.libera.chat".to_owned(),
                    port: 6697,
                    tls: true,
                    accent_color: Some("#7aa8ff".to_owned()),
                    accent_fg: Some("#1e222b".to_owned()),
                    nick: "alice".to_owned(),
                    alt_nicks: vec!["alice_".to_owned()],
                    username: Some("alice".to_owned()),
                    realname: Some("Alice".to_owned()),
                    sasl_username: Some("alice".to_owned()),
                    sasl_mechanism: Some("PLAIN".to_owned()),
                    has_sasl_password: true,
                    has_server_password: false,
                    autoconnect: true,
                    perform: vec!["MODE alice +i".to_owned()],
                    reconnect: true,
                    proxy_kind: None,
                    proxy_host: None,
                    proxy_port: None,
                    encoding: "utf-8".to_owned(),
                    byte_limit: 400,
                    auto_join: vec!["#rust".to_owned()],
                }],
            }],
        };
        let encoded_snapshot = encode_event_batch(&snapshot);
        assert_eq!(validate_json_frame(&encoded_snapshot), Ok(()));
        assert!(encoded_snapshot.contains("\"accent_color\":\"#7aa8ff\""));
        assert!(encoded_snapshot.contains("\"accent_fg\":\"#1e222b\""));
        assert!(encoded_snapshot.contains("\"tls\":true"));
    }

    #[test]
    fn encodes_server_profile_updated_event_without_secrets_or_channel_keys() {
        let batch = EventBatch {
            events: vec![Event::ServerProfileUpdated {
                profile: UiServerProfile {
                    server_id: ServerId(9),
                    profile_id: "libera".to_owned(),
                    name: "Libera".to_owned(),
                    host: "irc.libera.chat".to_owned(),
                    port: 6697,
                    tls: true,
                    accent_color: None,
                    accent_fg: None,
                    nick: "alice".to_owned(),
                    alt_nicks: vec!["alice_".to_owned()],
                    username: Some("ident".to_owned()),
                    realname: Some("Alice".to_owned()),
                    sasl_username: Some("acct".to_owned()),
                    sasl_mechanism: Some("PLAIN".to_owned()),
                    has_sasl_password: true,
                    has_server_password: false,
                    autoconnect: true,
                    perform: vec!["MODE alice +i".to_owned()],
                    reconnect: false,
                    proxy_kind: Some("socks5".to_owned()),
                    proxy_host: Some("127.0.0.1".to_owned()),
                    proxy_port: Some(1080),
                    encoding: "utf-8".to_owned(),
                    byte_limit: 400,
                    auto_join: vec!["#rust".to_owned()],
                },
            }],
        };
        let encoded = encode_event_batch(&batch);
        assert_eq!(validate_json_frame(&encoded), Ok(()));
        assert!(encoded.contains("\"type\":\"server_profile_updated\""));
        assert!(encoded.contains("\"server_id\":9"));
        assert!(encoded.contains("\"has_sasl_password\":true"));
        assert!(encoded.contains("\"has_server_password\":false"));
        assert!(encoded.contains("\"auto_join\":[\"#rust\"]"));
        assert!(!encoded.contains("s3cr3t"));
    }

    #[test]
    fn encodes_config_updated_event() {
        let batch = EventBatch {
            events: vec![Event::ConfigUpdated { revision: 7 }],
        };
        let encoded = encode_event_batch(&batch);
        assert_eq!(
            encoded,
            "{\"events\":[{\"type\":\"config_updated\",\"revision\":7}]}"
        );
        assert_eq!(validate_json_frame(&encoded), Ok(()));
    }

    #[test]
    fn decodes_update_config_payload_patch() {
        let frame = r##"{
            "type": "update_config",
            "payload": {
                "general": {
                    "language": "en",
                    "close_to_tray": true,
                    "link_behavior": "copy"
                },
                "appearance": {
                    "theme": "light",
                    "density": "compact",
                    "font_scale": 1.25,
                    "ui_font_size": 15,
                    "chat_font_size": 16,
                    "time_format": "12h",
                    "nick_colors": false,
                    "avatars": false,
                    "panel_visibility": "chat"
                },
                "messages": {
                    "highlights": ["zirc", "release"],
                    "system_events": "hidden",
                    "enter_mode": "ctrl-enter-to-send",
                    "long_message_mode": "block",
                    "mirc_colors": false,
                    "ignored": ["troll"],
                    "default_part": "bye",
                    "default_quit": "leaving",
                    "caps": {
                        "echo_message": false,
                        "typing": false,
                        "away_notify": false
                    }
                },
                "notifications": {
                    "enabled": false,
                    "dnd": true,
                    "active_window_suppress": false
                },
                "shortcuts": {
                    "overrides": {"open_settings": "Ctrl+,", "quick_switch": "Ctrl+K"}
                },
                "history": {
                    "logging": false,
                    "retention_days": 90,
                    "export_format": "markdown",
                    "per_network": {
                        "libera": {"logging": true, "retention_days": 14}
                    }
                },
                "privacy": {
                    "proxy_enabled": true,
                    "proxy_kind": "socks5",
                    "proxy_host": "127.0.0.1",
                    "proxy_port": 1080,
                    "tls_policy": "verify",
                    "previews": false,
                    "send_typing": false,
                    "sanitize": true
                },
                "advanced": {
                    "raw_log": true,
                    "log_level": "debug"
                },
                "servers": [{
                    "id": "libera",
                    "nick": "zirc",
                    "port": 6697,
                    "alt_nicks": ["zirc_", "zirc__"],
                    "auto_join": ["#rust", "#debian:key"],
                    "sasl_password": "s3cr3t",
                    "server_password": "hunter2",
                    "proxy_enabled": true,
                    "proxy_kind": "http",
                    "proxy_port": 8080
                }]
            }
        }"##;

        let decoded = decode_command_frame(frame).expect("frame should decode");
        let patch = match decoded {
            Command::UpdateConfig { patch } => *patch,
            other => panic!("unexpected command: {other:?}"),
        };
        assert_eq!(patch.validate(), Ok(()));

        let general = patch.general.expect("general");
        assert_eq!(general.language.as_deref(), Some("en"));
        assert_eq!(general.close_to_tray, Some(true));
        assert_eq!(general.link_behavior.as_deref(), Some("copy"));

        let appearance = patch.appearance.expect("appearance");
        assert_eq!(appearance.theme.as_deref(), Some("light"));
        assert_eq!(appearance.font_scale, Some(1.25));
        assert_eq!(appearance.ui_font_size, Some(15));

        let messages = patch.messages.expect("messages");
        assert_eq!(
            messages.highlights,
            Some(vec!["zirc".to_owned(), "release".to_owned()])
        );
        assert_eq!(messages.system_events.as_deref(), Some("hidden"));
        let caps = messages.caps.expect("caps");
        assert_eq!(caps.echo_message, Some(false));
        assert_eq!(caps.typing, Some(false));
        assert_eq!(caps.away_notify, Some(false));
        assert_eq!(caps.message_tags, None);

        let notifications = patch.notifications.expect("notifications");
        assert_eq!(notifications.enabled, Some(false));
        assert_eq!(notifications.dnd, Some(true));

        let shortcuts = patch.shortcuts.expect("shortcuts");
        let overrides = shortcuts.overrides.expect("overrides");
        assert_eq!(overrides.len(), 2);
        assert_eq!(
            overrides.get("open_settings").map(String::as_str),
            Some("Ctrl+,")
        );

        let history = patch.history.expect("history");
        assert_eq!(history.retention_days, Some(90));
        let per_network = history.per_network.expect("per_network");
        assert_eq!(
            per_network.get("libera").and_then(|o| o.retention_days),
            Some(14)
        );

        let privacy = patch.privacy.expect("privacy");
        assert_eq!(privacy.proxy_enabled, Some(true));
        assert_eq!(privacy.proxy_port, Some(1080));
        assert_eq!(privacy.send_typing, Some(false));

        let advanced = patch.advanced.expect("advanced");
        assert_eq!(advanced.log_level.as_deref(), Some("debug"));

        assert_eq!(patch.servers.len(), 1);
        let server = &patch.servers[0];
        assert_eq!(server.id, "libera");
        assert_eq!(server.nick.as_deref(), Some("zirc"));
        assert_eq!(
            server.auto_join.as_deref(),
            Some(&["#rust".to_owned(), "#debian:key".to_owned()][..])
        );
        assert!(!format!("{server:?}").contains("s3cr3t"));
        assert!(!format!("{server:?}").contains("hunter2"));
    }

    #[test]
    fn decodes_update_config_direct_patch_form() {
        let frame = r#"{"type":"update_config","patch":{"appearance":{"font_scale":1.0}}}"#;
        let decoded = decode_command_frame(frame).expect("frame should decode");
        match decoded {
            Command::UpdateConfig { patch } => {
                assert_eq!(patch.appearance.and_then(|a| a.font_scale), Some(1.0_f32));
            }
            other => panic!("unexpected command: {other:?}"),
        }
    }

    #[test]
    fn decodes_request_history_window_alias() {
        let decoded = decode_command_frame(
            r#"{"type":"request_history_window","payload":{"anchor":"42","server_id":1,"channel_id":7,"limit":50}}"#,
        )
        .expect("alias frame should decode");
        assert_eq!(
            decoded,
            Command::RequestHistoryWindow {
                server_id: ServerId(1),
                channel_id: ChannelId(7),
                anchor: Some(MsgId(42)),
                limit: 50,
            }
        );
    }

    #[test]
    fn decodes_join_channel_link_command() {
        let decoded = decode_command_frame(
            r##"{"type":"join_channel","payload":{"name":"#rust","server_id":1}}"##,
        )
        .expect("frame should decode");
        assert_eq!(
            decoded,
            Command::JoinChannel {
                server_id: ServerId(1),
                name: "#rust".to_owned(),
                key: None,
            }
        );

        let with_alias_and_key = decode_command_frame(
            r##"{"type":"join_channel","payload":{"channel":"#debian","server_id":"2","key":"open-sesame"}}"##,
        )
        .expect("frame should decode");
        assert_eq!(
            with_alias_and_key,
            Command::JoinChannel {
                server_id: ServerId(2),
                name: "#debian".to_owned(),
                key: Some("open-sesame".to_owned()),
            }
        );

        // `name` wins over the `channel` alias when both are provided.
        let both = decode_command_frame(
            r##"{"type":"join_channel","name":"#name","channel":"#alias","server_id":3,"key":null}"##,
        )
        .expect("frame should decode");
        assert_eq!(
            both,
            Command::JoinChannel {
                server_id: ServerId(3),
                name: "#name".to_owned(),
                key: None,
            }
        );
    }

    #[test]
    fn decode_rejects_malformed_join_channel_frames() {
        for frame in [
            r##"{"type":"join_channel","payload":{"server_id":1}}"##,
            r##"{"type":"join_channel","payload":{"name":"","server_id":1}}"##,
            r##"{"type":"join_channel","payload":{"name":"   ","server_id":1}}"##,
            r##"{"type":"join_channel","payload":{"name":"#a b","server_id":1}}"##,
            r##"{"type":"join_channel","payload":{"name":"#a\nb","server_id":1}}"##,
            r##"{"type":"join_channel","payload":{"name":5,"server_id":1}}"##,
            r##"{"type":"join_channel","payload":{"name":"#rust"}}"##,
            r##"{"type":"join_channel","payload":{"name":"#rust","server_id":1,"key":7}}"##,
            r##"{"type":"join_channel","payload":{"name":"#rust","server_id":1,"key":"bad key"}}"##,
            r##"{"type":"join_channel","payload":{"channel":[],"server_id":1}}"##,
        ] {
            assert!(
                matches!(
                    decode_command_frame(frame),
                    Err(JsonCodecError::InvalidField(_))
                ),
                "expected InvalidField for {frame}"
            );
        }

        let long_name = format!(
            r##"{{"type":"join_channel","payload":{{"name":"#{}","server_id":1}}}}"##,
            "a".repeat(300)
        );
        assert!(matches!(
            decode_command_frame(&long_name),
            Err(JsonCodecError::InvalidField(_))
        ));
    }

    #[test]
    fn decode_rejects_invalid_frames() {
        assert!(matches!(
            decode_command_frame(r#"{"type":123,"patch":{}}"#),
            Err(JsonCodecError::InvalidField(_))
        ));
        assert!(matches!(
            decode_command_frame(r#"{"patch":{}}"#),
            Err(JsonCodecError::InvalidField(_))
        ));
        assert!(matches!(
            decode_command_frame(r#"{"type":"update_config"}"#),
            Err(JsonCodecError::InvalidField(_))
        ));
        assert!(matches!(
            decode_command_frame(r#"{"type":"update_config","patch":[]}"#),
            Err(JsonCodecError::InvalidField(_))
        ));
        assert!(matches!(
            decode_command_frame(
                r#"{"type":"update_config","patch":{"appearance":{"font_scale":"big"}}}"#
            ),
            Err(JsonCodecError::InvalidField(_))
        ));
        assert!(matches!(
            decode_command_frame(
                r#"{"type":"update_config","patch":{"messages":{"mirc_colors":"yes"}}}"#
            ),
            Err(JsonCodecError::InvalidField(_))
        ));
        assert!(matches!(
            decode_command_frame(r#"{"type":"update_config","patch":{"servers":[{"nick":"x"}]}}"#),
            Err(JsonCodecError::InvalidField(_))
        ));
        assert!(matches!(
            decode_command_frame(r#"{"type":"send_message","payload":{}}"#),
            Err(JsonCodecError::InvalidField(_))
        ));
        assert!(matches!(
            decode_command_frame(r#"{"type":"open_settings","payload":{}}"#),
            Err(JsonCodecError::UnsupportedCommand(_))
        ));
        assert!(matches!(
            decode_command_frame("not json"),
            Err(JsonCodecError::InvalidSyntax(_))
        ));

        let oversized = format!(
            "{{\"type\":\"update_config\",\"patch\":{{\"general\":{{\"language\":\"{}\"}}}}}}",
            "a".repeat(MAX_JSON_BYTES)
        );
        assert!(matches!(
            decode_command_frame(&oversized),
            Err(JsonCodecError::InputTooLarge { .. })
        ));

        let mut deep = String::from("{\"type\":\"update_config\",\"patch\":");
        for _ in 0..(MAX_JSON_DEPTH + 2) {
            deep.push('[');
        }
        for _ in 0..(MAX_JSON_DEPTH + 2) {
            deep.push(']');
        }
        deep.push('}');
        assert!(matches!(
            decode_command_frame(&deep),
            Err(JsonCodecError::DepthExceeded { .. })
        ));
    }

    #[test]
    fn validates_exact_frame_size_and_depth_boundaries() {
        let prefix = "{\"pad\":\"";
        let suffix = "\"}";
        let pad_len = MAX_JSON_BYTES - prefix.len() - suffix.len();
        let exact = format!("{prefix}{}{suffix}", "x".repeat(pad_len));
        assert_eq!(exact.len(), MAX_JSON_BYTES);
        assert_eq!(validate_json_frame(&exact), Ok(()));

        let too_large = format!("{prefix}{}{suffix}", "x".repeat(pad_len + 1));
        assert_eq!(too_large.len(), MAX_JSON_BYTES + 1);
        assert!(matches!(
            validate_json_frame(&too_large),
            Err(JsonCodecError::InputTooLarge {
                actual,
                limit: MAX_JSON_BYTES
            }) if actual == MAX_JSON_BYTES + 1
        ));
        assert!(matches!(
            decode_command_frame(&too_large),
            Err(JsonCodecError::InputTooLarge { .. })
        ));

        let exact_depth = format!(
            "{}{}",
            "[".repeat(MAX_JSON_DEPTH),
            "]".repeat(MAX_JSON_DEPTH)
        );
        assert_eq!(validate_json_frame(&exact_depth), Ok(()));

        let too_deep = format!(
            "{}{}",
            "[".repeat(MAX_JSON_DEPTH + 1),
            "]".repeat(MAX_JSON_DEPTH + 1)
        );
        assert_eq!(
            validate_json_frame(&too_deep),
            Err(JsonCodecError::DepthExceeded {
                limit: MAX_JSON_DEPTH
            })
        );
    }

    #[test]
    fn every_chunked_event_frame_stays_within_64k_budget_and_256k_hard_cap() {
        let assert_within_limits = |frames: &[String], label: &str| {
            assert!(!frames.is_empty(), "{label}: expected at least one frame");
            for (idx, frame) in frames.iter().enumerate() {
                assert_eq!(
                    validate_json_frame(frame),
                    Ok(()),
                    "{label}: frame {idx} failed validation"
                );
                assert!(
                    frame.len() <= MAX_JSON_BYTES,
                    "{label}: frame {idx} is {} bytes, exceeding the 64 KiB budget {}",
                    frame.len(),
                    MAX_JSON_BYTES
                );
                assert!(
                    frame.len() <= MAX_ENCODED_FRAME_BYTES,
                    "{label}: frame {idx} exceeds the 256 KiB hard cap"
                );
            }
        };

        let messages = EventBatch {
            events: vec![Event::MessagesAppended {
                server_id: ServerId(1),
                channel_id: ChannelId(42),
                messages: (1..=51)
                    .map(|i| make_message(i, "alice", "hello world"))
                    .collect(),
                unread_delta: 1,
                mention_delta: 0,
            }],
        };
        assert_within_limits(&encode_event_batch_chunked(&messages), "messages");

        let members = EventBatch {
            events: vec![Event::MembersDelta {
                server_id: ServerId(1),
                channel_id: ChannelId(42),
                added: (0..257)
                    .map(|i| {
                        let nick = format!("user{i}");
                        MemberView {
                            key: NickKey::normalize(&nick, CaseMapping::Rfc1459),
                            nick,
                            highest_prefix: Some('+'),
                            is_away: false,
                        }
                    })
                    .collect(),
                removed: Vec::new(),
                updated: Vec::new(),
            }],
        };
        assert_within_limits(&encode_event_batch_chunked(&members), "members");

        let hits = EventBatch {
            events: vec![Event::SearchResults {
                request_id: 5,
                hits: (0..201)
                    .map(|i| SearchHit {
                        msg_id: MsgId(i + 1),
                        match_start: 0,
                        match_end: 4,
                        snippet_match_start: 0,
                        snippet_match_end: 4,
                        snippet: "rust".to_owned(),
                        sender: "alice".to_owned(),
                        timestamp_ms: 0,
                        server_id: None,
                        channel_id: None,
                        channel_name: None,
                    })
                    .collect(),
            }],
        };
        assert_within_limits(&encode_event_batch_chunked(&hits), "hits");

        let huge_text = "\"".repeat(100_000);
        let mut huge_message = make_message(1, "alice", &huge_text);
        huge_message.spans.push(TextSpan {
            kind: SpanKind::Text,
            text: "tail".to_owned(),
            style: TextStyle::default(),
        });
        let split = EventBatch {
            events: vec![Event::MessagesAppended {
                server_id: ServerId(1),
                channel_id: ChannelId(42),
                messages: vec![huge_message],
                unread_delta: 0,
                mention_delta: 0,
            }],
        };
        let split_frames = encode_event_batch_chunked(&split);
        assert!(split_frames.len() >= 3);
        assert_within_limits(&split_frames, "split-span message");
    }

    #[test]
    fn encodes_and_chunks_channel_list_results_at_200_boundary() {
        let make_event = |count: usize, done: bool, truncated: bool| Event::ChannelListResults {
            server_id: ServerId(7),
            channels: (0..count)
                .map(|i| ChannelListEntry {
                    name: format!("#ch{i}"),
                    user_count: i as u32,
                    topic: format!("topic {i}"),
                })
                .collect(),
            done,
            truncated,
        };

        let single = encode_event_batch_chunked(&EventBatch {
            events: vec![make_event(2, true, false)],
        });
        assert_eq!(single.len(), 1);
        assert_eq!(validate_json_frame(&single[0]), Ok(()));
        assert!(single[0].contains("\"type\":\"channel_list_results\""));
        assert!(single[0].contains("\"server_id\":7"));
        assert!(single[0].contains("{\"name\":\"#ch0\",\"user_count\":0,\"topic\":\"topic 0\"}"));
        assert!(single[0].contains("\"done\":true"));
        assert!(single[0].contains("\"truncated\":false"));

        let frames_200 = encode_event_batch_chunked(&EventBatch {
            events: vec![make_event(200, true, true)],
        });
        assert_eq!(frames_200.len(), 1);
        assert!(frames_200[0].contains("\"done\":true"));
        assert!(frames_200[0].contains("\"truncated\":true"));
        assert_eq!(count_occurrences(&frames_200[0], "\"user_count\":"), 200);
        assert_eq!(validate_json_frame(&frames_200[0]), Ok(()));

        let frames_201 = encode_event_batch_chunked(&EventBatch {
            events: vec![make_event(201, true, false)],
        });
        assert_eq!(frames_201.len(), 2);
        for (idx, frame) in frames_201.iter().enumerate() {
            assert_eq!(validate_json_frame(frame), Ok(()));
            assert!(frame.len() <= MAX_ENCODED_FRAME_BYTES);
            assert!(frame.contains("\"server_id\":7"));
            let expected_done = idx == 1;
            assert_eq!(
                frame.contains("\"done\":true"),
                expected_done,
                "only the final chunk must carry done=true"
            );
        }
        assert_eq!(count_occurrences(&frames_201[0], "\"user_count\":"), 200);
        assert_eq!(count_occurrences(&frames_201[1], "\"user_count\":"), 1);

        let frames_1000 = encode_event_batch_chunked(&EventBatch {
            events: vec![make_event(1000, true, true)],
        });
        assert_eq!(frames_1000.len(), 5);
        for (idx, frame) in frames_1000.iter().enumerate() {
            assert!(frame.len() <= MAX_JSON_BYTES);
            assert_eq!(validate_json_frame(frame), Ok(()));
            assert_eq!(frame.contains("\"done\":true"), idx == 4);
            assert!(frame.contains("\"truncated\":true"));
        }

        let empty = encode_event_batch_chunked(&EventBatch {
            events: vec![make_event(0, true, false)],
        });
        assert_eq!(empty.len(), 1);
        assert!(empty[0].contains("\"channels\":[]"));
        assert!(empty[0].contains("\"done\":true"));
    }

    #[test]
    fn encodes_channel_list_favorite_and_mute_change_events() {
        let batch = EventBatch {
            events: vec![
                Event::ChannelListUpdated {
                    server_id: ServerId(4),
                    channels: vec![ChannelSummary {
                        id: ChannelId(42),
                        name: "#favorites".to_owned(),
                        is_direct: false,
                        is_favorite: true,
                        unread_count: 2,
                        mention_count: 1,
                        modes: "mt".to_owned(),
                        member_count: 12,
                    }],
                },
                Event::ChannelMuteChanged {
                    server_id: ServerId(4),
                    channel_id: ChannelId(42),
                    muted: true,
                },
            ],
        };
        let frames = encode_event_batch_chunked(&batch);
        assert_eq!(frames.len(), 1);
        let json = &frames[0];
        assert_eq!(validate_json_frame(json), Ok(()));
        assert!(json.contains("\"is_favorite\":true"));
        assert!(json.contains("\"modes\":\"mt\",\"member_count\":12"));
        assert!(json.contains(
            "\"type\":\"channel_mute_changed\",\"server_id\":4,\"channel_id\":42,\"muted\":true"
        ));
    }

    #[test]
    fn control_chars_in_message_content_are_escaped_as_json() {
        let text = "nul\u{0000}soh\u{0001}bs\u{0008}vt\u{000b}ff\u{000c}us\u{001f}\"quote\" \\ slash \u{2028}\u{2029}";
        let msg = make_message(3, "alice", text);
        let batch = EventBatch {
            events: vec![Event::MessagesAppended {
                server_id: ServerId(1),
                channel_id: ChannelId(42),
                messages: vec![msg],
                unread_delta: 0,
                mention_delta: 0,
            }],
        };
        let frames = encode_event_batch_chunked(&batch);
        assert_eq!(frames.len(), 1);
        let json = &frames[0];
        assert_eq!(validate_json_frame(json), Ok(()));
        assert!(
            !json.chars().any(|ch| (ch as u32) < 0x20),
            "encoded frame must not contain raw control characters"
        );
        for escaped in [
            "\\u0000",
            "\\u0001",
            "\\b",
            "\\u000b",
            "\\f",
            "\\u001f",
            "\\\"quote\\\"",
            "\\\\ slash",
            "\\u2028",
            "\\u2029",
        ] {
            assert!(
                json.contains(escaped),
                "expected escaped sequence {escaped:?} in encoded frame: {json}"
            );
        }
        assert!(!json.contains('\u{2028}'));
        assert!(!json.contains('\u{2029}'));
    }

    #[test]
    fn encodes_message_delivery_states_and_updates() {
        let mut pending = make_message(1, "alice", "hello");
        pending.delivery = Some(DeliveryState::Pending);
        let mut sent = make_message(2, "alice", "hello");
        sent.delivery = Some(DeliveryState::Sent);
        let mut failed = make_message(3, "alice", "hello");
        failed.delivery = Some(DeliveryState::Failed);
        let incoming = make_message(4, "bob", "hello");

        let batch = EventBatch {
            events: vec![
                Event::MessagesAppended {
                    server_id: ServerId(1),
                    channel_id: ChannelId(42),
                    messages: vec![pending, sent, failed, incoming],
                    unread_delta: 0,
                    mention_delta: 0,
                },
                Event::MessageDeliveryUpdated {
                    server_id: ServerId(1),
                    channel_id: ChannelId(42),
                    msg_id: MsgId(1),
                    server_msgid: Some("srv-9".to_owned()),
                    delivery: DeliveryState::Sent,
                },
            ],
        };
        let encoded = encode_event_batch(&batch);
        assert_eq!(validate_json_frame(&encoded), Ok(()));
        assert!(encoded.contains("\"id\":1,\"server_msgid\":null"));
        assert!(encoded.contains("\"delivery\":\"pending\""));
        assert!(encoded.contains("\"delivery\":\"sent\""));
        assert!(encoded.contains("\"delivery\":\"failed\""));
        assert!(encoded.contains("\"delivery\":null"));
        assert!(encoded.contains(
            "\"type\":\"message_delivery_updated\",\"server_id\":1,\"channel_id\":42,\"msg_id\":1,\"server_msgid\":\"srv-9\",\"delivery\":\"sent\""
        ));

        let null_msgid = encode_event_batch(&EventBatch {
            events: vec![Event::MessageDeliveryUpdated {
                server_id: ServerId(2),
                channel_id: ChannelId(7),
                msg_id: MsgId(5),
                server_msgid: None,
                delivery: DeliveryState::Failed,
            }],
        });
        assert_eq!(validate_json_frame(&null_msgid), Ok(()));
        assert!(null_msgid.contains("\"server_msgid\":null"));
        assert!(null_msgid.contains("\"delivery\":\"failed\""));
    }

    #[test]
    fn encodes_thread_loaded_root_and_chunked_replies() {
        let mut root = make_message(1, "alice", "thread root");
        root.server_msgid = Some("root-1".to_owned());
        let replies: Vec<ChatMessageView> = (2..=52)
            .map(|id| {
                let mut reply = make_message(id, "bob", "reply body");
                reply.server_msgid = Some(format!("reply-{id}"));
                reply.reply_to = Some("root-1".to_owned());
                reply
            })
            .collect();
        let batch = EventBatch {
            events: vec![Event::ThreadLoaded {
                request_id: 42,
                server_id: ServerId(3),
                channel_id: ChannelId(7),
                root: Some(root),
                replies,
            }],
        };
        let frames = encode_event_batch_chunked(&batch);
        assert_eq!(frames.len(), 2);
        for frame in &frames {
            assert_eq!(validate_json_frame(frame), Ok(()));
            assert!(frame.len() <= MAX_ENCODED_FRAME_BYTES);
            assert!(frame.contains("\"type\":\"thread_loaded\""));
            assert!(frame.contains("\"request_id\":42"));
        }
        assert!(frames[0].contains("\"root\":{\"id\":1"));
        assert!(frames[0].contains("\"server_msgid\":\"root-1\""));
        assert!(frames[0].contains("\"reply-2\""));
        assert!(!frames[1].contains("\"root\":{\"id\":1"));
        assert!(frames[1].contains("\"root\":null"));
        assert!(frames[1].contains("\"reply-52\""));

        let empty = EventBatch {
            events: vec![Event::ThreadLoaded {
                request_id: 9,
                server_id: ServerId(3),
                channel_id: ChannelId(7),
                root: None,
                replies: Vec::new(),
            }],
        };
        let encoded = encode_event_batch(&empty);
        assert_eq!(validate_json_frame(&encoded), Ok(()));
        assert!(encoded.contains(
            "\"type\":\"thread_loaded\",\"request_id\":9,\"server_id\":3,\"channel_id\":7,\"count\":0,\"root\":null,\"replies\":[]"
        ));
    }

    #[test]
    fn encodes_raw_log_lines_chunked_with_done_only_on_last_frame() {
        let entries: Vec<RawLogEntry> = (0..250)
            .map(|i| RawLogEntry {
                server_id: ServerId(2),
                direction: if i % 2 == 0 {
                    RawLogDirection::In
                } else {
                    RawLogDirection::Out
                },
                line: format!("PRIVMSG #test :line-{i} \"quoted\" \u{0001}"),
                timestamp_ms: 1_700_000_000_000 + i,
            })
            .collect();
        let batch = EventBatch {
            events: vec![Event::RawLogLines {
                request_id: 77,
                entries,
                done: true,
            }],
        };
        let frames = encode_event_batch_chunked(&batch);
        assert_eq!(frames.len(), 3);
        for (idx, frame) in frames.iter().enumerate() {
            assert_eq!(validate_json_frame(frame), Ok(()));
            assert!(frame.len() <= MAX_ENCODED_FRAME_BYTES);
            assert!(frame.contains("\"type\":\"raw_log_lines\""));
            assert!(frame.contains("\"request_id\":77"));
            let expected_done = if idx == 2 { "true" } else { "false" };
            assert!(frame.contains(&format!("\"done\":{expected_done}")));
        }
        assert_eq!(
            frames[0].matches("\"server_id\":").count(),
            MAX_RAW_LOG_PER_FRAME
        );
        assert_eq!(
            frames[1].matches("\"server_id\":").count(),
            MAX_RAW_LOG_PER_FRAME
        );
        assert_eq!(frames[2].matches("\"server_id\":").count(), 50);
        assert!(frames[0].contains("\"direction\":\"in\""));
        assert!(frames[0].contains("line-0"));

        let empty = encode_event_batch(&EventBatch {
            events: vec![Event::RawLogLines {
                request_id: 5,
                entries: Vec::new(),
                done: true,
            }],
        });
        assert_eq!(
            empty,
            "{\"events\":[{\"type\":\"raw_log_lines\",\"request_id\":5,\"entries\":[],\"done\":true}]}"
        );
    }

    #[test]
    fn decodes_request_raw_log_filters_and_aliases() {
        assert_eq!(
            decode_command_frame(
                r#"{"type":"request_raw_log","payload":{"request_id":12,"server_id":3,"direction":"in","command":"priv","limit":200}}"#
            ),
            Ok(Command::RequestRawLog {
                request_id: 12,
                server_id: Some(ServerId(3)),
                direction: Some(RawLogDirection::In),
                command: Some("PRIV".to_owned()),
                limit: Some(200),
            })
        );
        assert_eq!(
            decode_command_frame(
                r#"{"type":"request_raw_log","payload":{"request_id":"9","server_id":null,"direction":"all","filter":"JOIN"}}"#
            ),
            Ok(Command::RequestRawLog {
                request_id: 9,
                server_id: None,
                direction: None,
                command: Some("JOIN".to_owned()),
                limit: Some(DEFAULT_RAW_LOG_LIMIT),
            })
        );
        let clamped = decode_command_frame(
            r#"{"type":"request_raw_log","payload":{"request_id":1,"limit":99999}}"#,
        );
        assert_eq!(
            clamped,
            Ok(Command::RequestRawLog {
                request_id: 1,
                server_id: None,
                direction: None,
                command: None,
                limit: Some(DEFAULT_RAW_LOG_LIMIT),
            })
        );
        assert!(
            decode_command_frame(
                r#"{"type":"request_raw_log","payload":{"direction":"sideways"}}"#
            )
            .is_err()
        );
        assert!(
            decode_command_frame(r#"{"type":"request_raw_log","payload":{"command":"PRIV MSG"}}"#)
                .is_err()
        );
    }
}
