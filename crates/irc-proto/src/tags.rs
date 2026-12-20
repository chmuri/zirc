//! IRCv3 `message-tags` escaping and unescaping utilities.

/// Unescapes an IRCv3 tag value according to the specification:
/// - `\:` → `;`
/// - `\s` → ` ` (ASCII space)
/// - `\\` → `\`
/// - `\r` → CR (`0x0D`)
/// - `\n` → LF (`0x0A`)
/// - Trailing lone `\` is dropped.
/// - Unknown `\X` sequence yields `X`.
pub fn unescape_tag_value(raw: &[u8]) -> Vec<u8> {
    if !raw.contains(&b'\\') {
        return raw.to_vec();
    }

    let mut out = Vec::with_capacity(raw.len());
    let mut iter = raw.iter().copied();
    while let Some(b) = iter.next() {
        if b == b'\\' {
            match iter.next() {
                Some(b':') => out.push(b';'),
                Some(b's') => out.push(b' '),
                Some(b'\\') => out.push(b'\\'),
                Some(b'r') => out.push(b'\r'),
                Some(b'n') => out.push(b'\n'),
                Some(other) => out.push(other),
                None => break,
            }
        } else {
            out.push(b);
        }
    }
    out
}

/// Escapes a tag value according to the IRCv3 `message-tags` specification.
pub fn escape_tag_value(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for ch in value.chars() {
        match ch {
            ';' => out.push_str("\\:"),
            ' ' => out.push_str("\\s"),
            '\\' => out.push_str("\\\\"),
            '\r' => out.push_str("\\r"),
            '\n' => out.push_str("\\n"),
            other => out.push(other),
        }
    }
    out
}
