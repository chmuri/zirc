//! Pure-`std` JSON serialization and bounded validation codec for `irc-ui` IPC.
//!
//! Avoids `serde`/`serde_json` per `docs/adr/0002-zero-bloat-policy.md`.

use std::fmt::{self, Write as _};

use irc_core::{
    ConnectionState, DisconnectReason, Event, EventBatch, NoticeSeverity, SuggestedAction,
};

/// Hard upper bound for incoming JSON command frames (64 KiB).
pub const MAX_JSON_BYTES: usize = 65_536;

/// Hard upper bound for JSON nesting depth in incoming frames.
pub const MAX_JSON_DEPTH: usize = 16;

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

fn push_event(out: &mut String, event: &Event) {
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
                    ",\"is_direct\":{},\"is_favorite\":{},\"unread_count\":{},\"mention_count\":{}}}",
                    ch.is_direct, ch.is_favorite, ch.unread_count, ch.mention_count
                );
            }
            out.push_str("]}");
        }
        Event::MessagesAppended {
            server_id,
            channel_id,
            messages,
            unread_delta,
            mention_delta,
        } => {
            let _ = write!(
                out,
                "{{\"type\":\"messages_appended\",\"server_id\":{},\"channel_id\":{},\"count\":{},\"unread_delta\":{unread_delta},\"mention_delta\":{mention_delta}}}",
                server_id.0,
                channel_id.0,
                messages.len()
            );
        }
        Event::HistoryWindowLoaded {
            server_id,
            channel_id,
            messages,
            has_more_before,
        } => {
            let _ = write!(
                out,
                "{{\"type\":\"history_window_loaded\",\"server_id\":{},\"channel_id\":{},\"count\":{},\"has_more_before\":{has_more_before}}}",
                server_id.0,
                channel_id.0,
                messages.len()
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
        Event::TopicChanged {
            server_id,
            channel_id,
            topic_spans,
            set_by,
        } => {
            let _ = write!(
                out,
                "{{\"type\":\"topic_changed\",\"server_id\":{},\"channel_id\":{},\"span_count\":{},\"set_by\":",
                server_id.0,
                channel_id.0,
                topic_spans.len()
            );
            if let Some(nick) = set_by {
                push_json_string(out, nick);
            } else {
                out.push_str("null");
            }
            out.push('}');
        }
        Event::MembersDelta {
            server_id,
            channel_id,
            added,
            removed,
            updated,
        } => {
            let _ = write!(
                out,
                "{{\"type\":\"members_delta\",\"server_id\":{},\"channel_id\":{},\"added\":{},\"removed\":{},\"updated\":{}}}",
                server_id.0,
                channel_id.0,
                added.len(),
                removed.len(),
                updated.len()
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
        Event::SearchResults { request_id, hits } => {
            let _ = write!(
                out,
                "{{\"type\":\"search_results\",\"request_id\":{request_id},\"hit_count\":{}}}",
                hits.len()
            );
        }
        Event::QuickSwitchResults { items } => {
            out.push_str("{\"type\":\"quick_switch_results\",\"items\":[");
            for (idx, item) in items.iter().enumerate() {
                if idx > 0 {
                    out.push(',');
                }
                let _ = write!(
                    out,
                    "{{\"server_id\":{},\"channel_id\":{},\"label\":",
                    item.server_id.0, item.channel_id.0
                );
                push_json_string(out, &item.label);
                let _ = write!(out, ",\"score\":{}}}", item.score);
            }
            out.push_str("]}");
        }
        Event::UserFriendlyNotice {
            server_id,
            severity,
            title,
            body,
            action,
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
    }
}

/// Serializes an [`EventBatch`] into deterministic JSON.
#[must_use]
pub fn encode_event_batch(batch: &EventBatch) -> String {
    let mut out = String::with_capacity(32 + batch.events.len() * 64);
    out.push_str("{\"events\":[");
    for (idx, event) in batch.events.iter().enumerate() {
        if idx > 0 {
            out.push(',');
        }
        push_event(&mut out, event);
    }
    out.push_str("]}");
    out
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

#[cfg(test)]
mod tests {
    use super::*;
    use irc_core::{ChannelId, QuickSwitchItem, ServerId};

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
                        label: "#rust-pl".to_owned(),
                        score: 99,
                    }],
                },
                Event::UserFriendlyNotice {
                    server_id: Some(ServerId(1)),
                    severity: NoticeSeverity::Warning,
                    title: "Nick taken".to_owned(),
                    body: "Try \"alice_\"".to_owned(),
                    action: Some(SuggestedAction::UseAlternateNick("alice_".to_owned())),
                },
            ],
        };
        let encoded = encode_event_batch(&batch);
        assert!(encoded.contains("\"type\":\"quick_switch_results\""));
        assert!(encoded.contains("\"#rust-pl\""));
        assert!(encoded.contains("\"Try \\\"alice_\\\"\""));
        assert!(encoded.contains("\"type\":\"use_alternate_nick\""));
        assert_eq!(validate_json_frame(&encoded), Ok(()));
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
}
