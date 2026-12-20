//! Anti-injection IRCv3 message serializer and UTF-8 safe `PRIVMSG` splitter.

use crate::tags::escape_tag_value;
use crate::{MAX_LINE_LEN, OwnedMessage, ProtoError, validate_wire_token};

/// Serializes an [`OwnedMessage`] into a single `\r\n`-terminated IRC wire line.
///
/// Rejects `\r`, `\n`, and `\0` in any tag key/value, prefix, command, or parameter.
/// Automatically prefixes the last parameter with `:` when it is empty, contains a
/// space, or begins with `:`.
pub fn serialize_message(msg: &OwnedMessage) -> Result<String, ProtoError> {
    let mut out = String::new();

    if !msg.tags.is_empty() {
        out.push('@');
        for (i, (key, value)) in msg.tags.iter().enumerate() {
            if i > 0 {
                out.push(';');
            }
            validate_wire_token(key)?;
            out.push_str(key);
            if let Some(val) = value {
                validate_wire_token(val)?;
                out.push('=');
                out.push_str(&escape_tag_value(val));
            }
        }
        out.push(' ');
    }

    if let Some(prefix) = &msg.prefix {
        validate_wire_token(prefix)?;
        out.push(':');
        out.push_str(prefix);
        out.push(' ');
    }

    if msg.command.is_empty() {
        return Err(ProtoError::EmptyCommand);
    }
    validate_wire_token(&msg.command)?;
    out.push_str(&msg.command);

    let last_idx = msg.params.len().saturating_sub(1);
    for (i, param) in msg.params.iter().enumerate() {
        validate_wire_token(param)?;
        out.push(' ');
        let needs_colon =
            i == last_idx && (param.is_empty() || param.contains(' ') || param.starts_with(':'));
        if needs_colon {
            out.push(':');
        }
        out.push_str(param);
    }

    let body_len = out.len();
    if body_len > MAX_LINE_LEN {
        return Err(ProtoError::LineTooLong {
            actual: body_len,
            max: MAX_LINE_LEN,
        });
    }

    out.push_str("\r\n");
    Ok(out)
}

/// Splits a long `PRIVMSG` payload into chunks that fit within `max_wire_len` bytes
/// once wrapped with the target and optional hostmask prefix overhead.
///
/// Splits are always aligned on UTF-8 character boundaries and prefer whitespace
/// when available within the chunk window.
pub fn split_privmsg<'a>(
    target: &str,
    text: &'a str,
    prefix_overhead: usize,
    max_wire_len: usize,
) -> Result<Vec<&'a str>, ProtoError> {
    validate_wire_token(target)?;
    validate_wire_token(text)?;

    // "PRIVMSG <target> :<text>\r\n"
    let fixed_overhead = prefix_overhead
        .saturating_add("PRIVMSG ".len())
        .saturating_add(target.len())
        .saturating_add(" :".len())
        .saturating_add("\r\n".len());

    let max_payload = max_wire_len.saturating_sub(fixed_overhead);
    if max_payload == 0 {
        return Err(ProtoError::LineTooLong {
            actual: fixed_overhead,
            max: max_wire_len,
        });
    }

    if text.is_empty() {
        return Ok(vec![""]);
    }

    let mut chunks = Vec::new();
    let mut remaining = text;

    while !remaining.is_empty() {
        if remaining.len() <= max_payload {
            chunks.push(remaining);
            break;
        }

        // Find the largest UTF-8 char boundary <= max_payload.
        let mut split_at = max_payload;
        while split_at > 0 && !remaining.is_char_boundary(split_at) {
            split_at -= 1;
        }
        if split_at == 0 {
            // Single character is wider than max_payload; emit that character whole.
            if let Some(ch) = remaining.chars().next() {
                split_at = ch.len_utf8();
            } else {
                break;
            }
        } else if let Some(ws) = remaining[..split_at].rfind(' ') {
            if ws > 0 {
                split_at = ws;
            }
        }

        chunks.push(&remaining[..split_at]);
        remaining = remaining[split_at..].trim_start_matches(' ');
    }

    Ok(chunks)
}
