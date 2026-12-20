//! Zero-copy IRCv3 wire line parser with hard DoS/OOM limits.

use crate::encoding::{FallbackEncoding, decode_bytes};
use crate::tags::unescape_tag_value;
use crate::{
    MAX_BODY_LEN, MAX_LINE_LEN, MAX_PARAMS, MAX_TAGS, MAX_TAGS_LEN, OwnedMessage, ParserLimits,
    Prefix, ProtoError, RawMessage, Tag,
};

/// Finds the first occurrence of `needle` in `haystack`.
#[inline]
fn find_byte(haystack: &[u8], needle: u8) -> Option<usize> {
    haystack.iter().position(|&b| b == needle)
}

/// Strips a single trailing `\r\n`, `\n`, or `\r` from a wire line.
#[inline]
fn strip_line_ending(line: &[u8]) -> &[u8] {
    if let Some(stripped) = line.strip_suffix(b"\r\n") {
        stripped
    } else if let Some(stripped) = line.strip_suffix(b"\n") {
        stripped
    } else if let Some(stripped) = line.strip_suffix(b"\r") {
        stripped
    } else {
        line
    }
}

/// Parses a single IRC/IRCv3 wire line using default hard limits.
pub fn parse_raw_message(line: &[u8]) -> Result<RawMessage<'_>, ProtoError> {
    parse_raw_message_with_limits(line, ParserLimits::default())
}

/// Parses a single IRC/IRCv3 wire line using caller-specified hard limits.
pub fn parse_raw_message_with_limits(
    line: &[u8],
    limits: ParserLimits,
) -> Result<RawMessage<'_>, ProtoError> {
    let line = strip_line_ending(line);
    if line.len() > limits.max_line_len {
        return Err(ProtoError::LineTooLong {
            actual: line.len(),
            max: limits.max_line_len,
        });
    }

    let mut rest = line;
    let mut tags = Vec::new();

    // 1. Optional IRCv3 tags section: @key=val;key2=val2<space>
    if let Some(after_at) = rest.strip_prefix(b"@") {
        let end = find_byte(after_at, b' ').ok_or(ProtoError::EmptyCommand)?;
        let tags_section = &after_at[..end];
        if tags_section.len() > limits.max_tags_len {
            return Err(ProtoError::LineTooLong {
                actual: tags_section.len(),
                max: limits.max_tags_len,
            });
        }
        if !tags_section.is_empty() {
            for entry in tags_section.split(|&b| b == b';') {
                if entry.is_empty() {
                    continue;
                }
                if tags.len() >= limits.max_tags {
                    return Err(ProtoError::TooManyTags {
                        max: limits.max_tags,
                    });
                }
                let (key, value) = match find_byte(entry, b'=') {
                    Some(eq) => (&entry[..eq], Some(&entry[eq + 1..])),
                    None => (entry, None),
                };
                if !key.is_empty() {
                    tags.push(Tag { key, value });
                }
            }
        }
        rest = &after_at[end + 1..];
        rest = skip_spaces(rest);
    }

    // Check body length limit independently of tags section.
    if rest.len() > limits.max_body_len {
        return Err(ProtoError::LineTooLong {
            actual: rest.len(),
            max: limits.max_body_len,
        });
    }

    // 2. Optional prefix: :nick!user@host<space>
    let prefix = if let Some(after_colon) = rest.strip_prefix(b":") {
        let end = find_byte(after_colon, b' ').ok_or(ProtoError::EmptyCommand)?;
        let raw = &after_colon[..end];
        rest = skip_spaces(&after_colon[end + 1..]);
        if raw.is_empty() {
            None
        } else {
            Some(Prefix { raw })
        }
    } else {
        None
    };

    // 3. Command token (required)
    if rest.is_empty() {
        return Err(ProtoError::EmptyCommand);
    }
    let (command, after_cmd) = match find_byte(rest, b' ') {
        Some(pos) => (&rest[..pos], skip_spaces(&rest[pos + 1..])),
        None => (rest, &[][..]),
    };
    if command.is_empty() {
        return Err(ProtoError::EmptyCommand);
    }

    // 4. Parameters (up to limits.max_params; trailing starts with ':')
    let mut params = Vec::new();
    let mut cursor = after_cmd;
    while !cursor.is_empty() {
        if params.len() >= limits.max_params {
            return Err(ProtoError::TooManyParams {
                max: limits.max_params,
            });
        }
        if let Some(trailing) = cursor.strip_prefix(b":") {
            params.push(trailing);
            break;
        }
        match find_byte(cursor, b' ') {
            Some(pos) => {
                params.push(&cursor[..pos]);
                cursor = skip_spaces(&cursor[pos + 1..]);
            }
            None => {
                params.push(cursor);
                break;
            }
        }
    }

    Ok(RawMessage {
        tags,
        prefix,
        command,
        params,
    })
}

#[inline]
fn skip_spaces(mut bytes: &[u8]) -> &[u8] {
    while let Some(rest) = bytes.strip_prefix(b" ") {
        bytes = rest;
    }
    bytes
}

impl Default for ParserLimits {
    fn default() -> Self {
        Self {
            max_line_len: MAX_LINE_LEN,
            max_tags_len: MAX_TAGS_LEN,
            max_body_len: MAX_BODY_LEN,
            max_tags: MAX_TAGS,
            max_params: MAX_PARAMS,
        }
    }
}

impl RawMessage<'_> {
    /// Converts this zero-copy wire message into an owned, decoded [`OwnedMessage`].
    pub fn to_owned_message(&self, fallback: FallbackEncoding) -> OwnedMessage {
        let tags = self
            .tags
            .iter()
            .map(|tag| {
                let key = decode_bytes(tag.key, fallback);
                let value = tag
                    .value
                    .map(|raw| decode_bytes(&unescape_tag_value(raw), fallback));
                (key, value)
            })
            .collect();

        let prefix = self.prefix.map(|p| decode_bytes(p.raw, fallback));
        let command = decode_bytes(self.command, fallback).to_ascii_uppercase();
        let params = self
            .params
            .iter()
            .map(|p| decode_bytes(p, fallback))
            .collect();

        OwnedMessage {
            tags,
            prefix,
            command,
            params,
        }
    }
}
