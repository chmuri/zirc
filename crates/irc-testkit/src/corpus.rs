//! Adversarial corpora and edge-case payload generators for security and DoS regression tests.

/// Representative adversarial XSS payloads for security regression tests.
pub const XSS_CORPUS: &[&str] = &[
    r#"<script>alert("xss")</script>"#,
    r#"<img src=x onerror=alert(1)>"#,
    r#"javascript:alert(document.cookie)"#,
    "data:text/html,<svg/onload=alert(1)>",
    "file:///etc/passwd",
    "normal\u{202E}reversed-bidi-spoof",
    r#"<svg onload="alert(1)">"#,
    r#"" onfocus=alert(1) autofocus=""#,
    r#"</title><script>alert(1)</script>"#,
];

/// Unicode bidirectional (Bidi) override and isolate spoofing payloads.
pub const BIDI_CORPUS: &[&str] = &[
    "admin\u{202E}gnp.exe",
    "\u{202D}ltr-override\u{202C}",
    "\u{202B}rtl-embedding\u{202C}",
    "\u{202A}ltr-embedding\u{202C}",
    "\u{2066}lri-isolate\u{2069}",
    "\u{2067}rli-isolate\u{2069}",
    "\u{2068}fsi-isolate\u{2069}",
];

/// Raw invalid UTF-8 byte sequences (Windows-1250 / ISO-8859-2 and truncated UTF-8).
pub const INVALID_UTF8_CORPUS: &[&[u8]] = &[
    // Windows-1250 "zażółć gęślą jaźń" fragment
    b"za\xbf\xf3\xb3\xe6 g\xea\x9cl\xb9 ja\x9f\xf1",
    // ISO-8859-2 "Cześć"
    b"Cze\xb6\xe6",
    // Truncated 2-byte UTF-8 sequence
    &[0xC3],
    // Truncated 3-byte UTF-8 sequence
    &[0xE2, 0x82],
    // Truncated 4-byte UTF-8 sequence
    &[0xF0, 0x9F, 0x98],
    // Lone continuation byte
    &[0x80, 0x81, 0xBF],
    // Overlong encoding of '/'
    &[0xC0, 0xAF],
];

/// Generates an oversized IRC line terminated with `\r\n` for line-limit DoS testing.
#[must_use]
pub fn oversized_line(total_len: usize) -> Vec<u8> {
    let prefix = b":attacker!u@h PRIVMSG #test :";
    let suffix = b"\r\n";
    let payload_len = total_len.saturating_sub(prefix.len() + suffix.len());
    let mut line = Vec::with_capacity(prefix.len() + payload_len + suffix.len());
    line.extend_from_slice(prefix);
    line.resize(prefix.len() + payload_len, b'A');
    line.extend_from_slice(suffix);
    line
}

/// Generates an IRCv3 message carrying `tag_count` tags for tag-limit DoS testing.
#[must_use]
pub fn excessive_tags_line(tag_count: usize) -> String {
    let mut out = String::with_capacity(tag_count * 10 + 32);
    out.push('@');
    for i in 0..tag_count {
        if i > 0 {
            out.push(';');
        }
        out.push('k');
        out.push_str(&i.to_string());
        out.push_str("=v");
    }
    out.push_str(" :nick!u@h PRIVMSG #test :hello\r\n");
    out
}
