//! Zero-dependency RFC 1459 / RFC 2812 and IRCv3 wire protocol crate.
//!
//! This crate intentionally knows nothing about sockets, channels, UI state,
//! or async runtimes. All parsing enforces hard bounds to defend against OOM/DoS.

#![forbid(unsafe_code)]

use std::fmt;

pub mod encoding;
pub mod framer;
pub mod parser;
pub mod serializer;
pub mod tags;

pub use encoding::{FallbackEncoding, decode_bytes};
pub use framer::LineFramer;
pub use parser::{parse_raw_message, parse_raw_message_with_limits};
pub use serializer::{serialize_message, split_privmsg};
pub use tags::{escape_tag_value, unescape_tag_value};

/// Maximum IRCv3 tag section length in bytes (excluding leading `@` and trailing space).
pub const MAX_TAGS_LEN: usize = 4096;

/// Maximum IRC message body length in bytes (excluding tags section).
pub const MAX_BODY_LEN: usize = 4096;

/// Maximum wire line length accepted by the parser (IRCv3 4096 B tags + 4096 B body).
pub const MAX_LINE_LEN: usize = MAX_TAGS_LEN + MAX_BODY_LEN;

/// Maximum number of IRCv3 tags allowed in a single message.
pub const MAX_TAGS: usize = 64;

/// Maximum number of parameters allowed in a single IRC command.
pub const MAX_PARAMS: usize = 15;

/// Configurable hard bounds enforced by [`parse_raw_message_with_limits`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ParserLimits {
    /// Maximum total wire line length in bytes.
    pub max_line_len: usize,
    /// Maximum length of the IRCv3 tag section in bytes.
    pub max_tags_len: usize,
    /// Maximum length of the message body (after tags) in bytes.
    pub max_body_len: usize,
    /// Maximum number of IRCv3 tags.
    pub max_tags: usize,
    /// Maximum number of command parameters.
    pub max_params: usize,
}

/// Errors produced while parsing or serializing IRC wire frames.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProtoError {
    /// Input line or section exceeded its configured hard byte limit.
    LineTooLong {
        /// Observed byte length.
        actual: usize,
        /// Configured hard maximum.
        max: usize,
    },
    /// Message contained more than [`MAX_TAGS`] IRCv3 tags.
    TooManyTags {
        /// Maximum tag count permitted.
        max: usize,
    },
    /// Message contained more than [`MAX_PARAMS`] command parameters.
    TooManyParams {
        /// Maximum parameter count permitted.
        max: usize,
    },
    /// Message had no command token.
    EmptyCommand,
    /// Outgoing message contained forbidden control bytes (`\r`, `\n`, or `\0`).
    ForbiddenControlByte(u8),
}

impl fmt::Display for ProtoError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::LineTooLong { actual, max } => {
                write!(f, "IRC line length {actual} exceeds hard limit {max}")
            }
            Self::TooManyTags { max } => write!(f, "IRC message exceeds {max} tags"),
            Self::TooManyParams { max } => write!(f, "IRC message exceeds {max} parameters"),
            Self::EmptyCommand => f.write_str("IRC line contains no command"),
            Self::ForbiddenControlByte(byte) => {
                write!(
                    f,
                    "forbidden control byte 0x{byte:02x} in outgoing IRC frame"
                )
            }
        }
    }
}

impl std::error::Error for ProtoError {}

/// Borrowed IRCv3 message tag (`@key=value`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Tag<'a> {
    /// Raw tag key (may start with `+` for client-only tags).
    pub key: &'a [u8],
    /// Optional raw escaped value slice.
    pub value: Option<&'a [u8]>,
}

/// Borrowed IRC message prefix (`:nick!user@host` or `:server`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Prefix<'a> {
    /// Raw prefix slice without the leading `:`.
    pub raw: &'a [u8],
}

/// Borrowed zero-copy representation of a single IRC/IRCv3 wire message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawMessage<'a> {
    /// Parsed IRCv3 tags (empty when absent).
    pub tags: Vec<Tag<'a>>,
    /// Optional message source prefix.
    pub prefix: Option<Prefix<'a>>,
    /// Command token (e.g. `b"PRIVMSG"`, `b"001"`).
    pub command: &'a [u8],
    /// Command parameter slices (last slice may represent trailing parameter).
    pub params: Vec<&'a [u8]>,
}

/// Owned, decoded representation of an IRC/IRCv3 message for cross-thread delivery.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OwnedMessage {
    /// Decoded IRCv3 tags (`(key, Option<unescaped_value>)`).
    pub tags: Vec<(String, Option<String>)>,
    /// Optional decoded source prefix.
    pub prefix: Option<String>,
    /// Uppercased command token.
    pub command: String,
    /// Decoded command parameters.
    pub params: Vec<String>,
}

/// Validates that an outgoing IRC string contains no CRLF or NUL injection bytes.
pub fn validate_wire_token(input: &str) -> Result<(), ProtoError> {
    for byte in input.bytes() {
        if matches!(byte, b'\r' | b'\n' | b'\0') {
            return Err(ProtoError::ForbiddenControlByte(byte));
        }
    }
    Ok(())
}

/// Validates hard frame length limits before full parsing.
pub fn validate_frame_bounds(line: &[u8]) -> Result<(), ProtoError> {
    if line.len() > MAX_LINE_LEN {
        return Err(ProtoError::LineTooLong {
            actual: line.len(),
            max: MAX_LINE_LEN,
        });
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_oversized_frame() {
        let oversized = vec![b'a'; MAX_LINE_LEN + 1];
        assert_eq!(
            validate_frame_bounds(&oversized),
            Err(ProtoError::LineTooLong {
                actual: MAX_LINE_LEN + 1,
                max: MAX_LINE_LEN,
            })
        );
    }

    #[test]
    fn rejects_crlf_injection() {
        assert_eq!(
            validate_wire_token("hello\r\nQUIT :bye"),
            Err(ProtoError::ForbiddenControlByte(b'\r'))
        );
        assert_eq!(
            validate_wire_token("hello\nworld"),
            Err(ProtoError::ForbiddenControlByte(b'\n'))
        );
        assert_eq!(
            validate_wire_token("hello\0world"),
            Err(ProtoError::ForbiddenControlByte(b'\0'))
        );
        assert!(validate_wire_token("hello #rust-pl").is_ok());
    }

    #[test]
    fn ircv3_msg_split_vectors() {
        let raw = parse_raw_message(b"@badge-info=;badges=global_mod/1;color=#1E90FF;display-name=ronni :ronni!ronni@ronni.tmi.twitch.tv PRIVMSG #dallas :ronni smells good\r\n")
            .unwrap();
        assert_eq!(raw.tags.len(), 4);
        assert_eq!(raw.tags[0].key, b"badge-info");
        assert_eq!(raw.tags[0].value, Some(&b""[..]));
        assert_eq!(
            raw.prefix.map(|p| p.raw),
            Some(&b"ronni!ronni@ronni.tmi.twitch.tv"[..])
        );
        assert_eq!(raw.command, b"PRIVMSG");
        assert_eq!(raw.params, vec![&b"#dallas"[..], &b"ronni smells good"[..]]);

        let numeric = parse_raw_message(b":irc.example.com 001 alice :Welcome home").unwrap();
        assert_eq!(numeric.command, b"001");
        assert_eq!(numeric.params, vec![&b"alice"[..], &b"Welcome home"[..]]);

        let empty_trailing = parse_raw_message(b"PRIVMSG #chan :").unwrap();
        assert_eq!(empty_trailing.params, vec![&b"#chan"[..], &b""[..]]);

        let bare_cmd = parse_raw_message(b"QUIT").unwrap();
        assert!(bare_cmd.tags.is_empty());
        assert!(bare_cmd.prefix.is_none());
        assert_eq!(bare_cmd.command, b"QUIT");
        assert!(bare_cmd.params.is_empty());
    }

    #[test]
    fn tag_escaping_and_unescaping_edges() {
        assert_eq!(
            unescape_tag_value(br"a\:b\sc\\d\re\nf\x\"),
            b"a;b c\\d\re\nfx".to_vec()
        );
        assert_eq!(escape_tag_value("a;b c\\d\re\nf"), r"a\:b\sc\\d\re\nf");

        let parsed = parse_raw_message(b"@+client-only=hello\\sworld;empty=;bare PING :server")
            .unwrap()
            .to_owned_message(FallbackEncoding::Utf8Lossy);
        assert_eq!(
            parsed.tags,
            vec![
                ("+client-only".to_owned(), Some("hello world".to_owned())),
                ("empty".to_owned(), Some(String::new())),
                ("bare".to_owned(), None),
            ]
        );
    }

    #[test]
    fn polish_encoding_fallbacks() {
        let utf8 = "zażółć gęślą jaźń".as_bytes();
        assert_eq!(
            decode_bytes(utf8, FallbackEncoding::Windows1250),
            "zażółć gęślą jaźń"
        );

        // Windows-1250 bytes for "ąśćłżź"
        let win1250 = [0xB9, 0x9C, 0xE6, 0xB3, 0xBF, 0x9F];
        assert_eq!(
            decode_bytes(&win1250, FallbackEncoding::Windows1250),
            "ąśćłżź"
        );

        // ISO-8859-2 bytes for "ąśćłżź"
        let iso2 = [0xB1, 0xB6, 0xE6, 0xB3, 0xBF, 0xBC];
        assert_eq!(decode_bytes(&iso2, FallbackEncoding::Iso8859_2), "ąśćłżź");

        // ISO-8859-1 bytes for "café"
        let iso1 = [b'c', b'a', b'f', 0xE9];
        assert_eq!(decode_bytes(&iso1, FallbackEncoding::Iso8859_1), "café");

        // Utf8Lossy replaces invalid sequence with U+FFFD
        assert!(decode_bytes(&[0xFF], FallbackEncoding::Utf8Lossy).contains('\u{FFFD}'));
    }

    #[test]
    fn serializer_msg_join_and_injection_guard() {
        let msg = OwnedMessage {
            tags: vec![
                ("foo".to_owned(), Some("bar baz;qux".to_owned())),
                ("flag".to_owned(), None),
            ],
            prefix: Some("nick!user@host".to_owned()),
            command: "PRIVMSG".to_owned(),
            params: vec!["#rust-pl".to_owned(), "hello world".to_owned()],
        };
        assert_eq!(
            serialize_message(&msg).unwrap(),
            "@foo=bar\\sbaz\\:qux;flag :nick!user@host PRIVMSG #rust-pl :hello world\r\n"
        );

        let colon_param = OwnedMessage {
            tags: vec![],
            prefix: None,
            command: "PRIVMSG".to_owned(),
            params: vec!["#chan".to_owned(), ":leading".to_owned()],
        };
        assert_eq!(
            serialize_message(&colon_param).unwrap(),
            "PRIVMSG #chan ::leading\r\n"
        );

        let injected = OwnedMessage {
            tags: vec![],
            prefix: None,
            command: "PRIVMSG".to_owned(),
            params: vec!["#chan".to_owned(), "bad\r\nQUIT".to_owned()],
        };
        assert_eq!(
            serialize_message(&injected),
            Err(ProtoError::ForbiddenControlByte(b'\r'))
        );
    }

    #[test]
    fn split_privmsg_preserves_utf8_emoji_boundaries() {
        let text = "😀😀😀😀😀"; // 5 * 4 = 20 bytes
        let chunks = split_privmsg("#test", text, 0, 26).unwrap();
        // Fixed overhead: "PRIVMSG #test :\r\n" = 17 bytes -> max_payload = 9 bytes -> 2 emojis (8 B) per chunk
        assert_eq!(chunks, vec!["😀😀", "😀😀", "😀"]);
    }

    #[test]
    fn enforces_hard_tag_and_param_limits() {
        let mut line = String::from("@");
        for i in 0..=MAX_TAGS {
            if i > 0 {
                line.push(';');
            }
            line.push_str(&format!("t{i}=1"));
        }
        line.push_str(" PING");
        assert_eq!(
            parse_raw_message(line.as_bytes()),
            Err(ProtoError::TooManyTags { max: MAX_TAGS })
        );

        let too_many_params = "CMD p1 p2 p3 p4 p5 p6 p7 p8 p9 p10 p11 p12 p13 p14 p15 p16";
        assert_eq!(
            parse_raw_message(too_many_params.as_bytes()),
            Err(ProtoError::TooManyParams { max: MAX_PARAMS })
        );

        let custom = ParserLimits {
            max_line_len: 128,
            max_tags_len: 64,
            max_body_len: 64,
            max_tags: 2,
            max_params: 2,
        };
        assert_eq!(
            parse_raw_message_with_limits(b"@a=1;b=2;c=3 PING", custom),
            Err(ProtoError::TooManyTags { max: 2 })
        );
    }

    #[test]
    fn line_framer_handles_chunks_and_overflow_resync() {
        let mut framer = LineFramer::new(16);
        assert!(framer.push(b"PING :").is_empty());
        assert_eq!(framer.buffered_len(), 6);
        assert_eq!(
            framer.push(b"one\r\nPONG :two\n"),
            vec![b"PING :one".to_vec(), b"PONG :two".to_vec()]
        );

        // Overflow line followed by a valid line
        let overflow = b"THIS_LINE_IS_WAY_TOO_LONG_FOR_LIMIT\r\nOK\r\n";
        assert_eq!(framer.push(overflow), vec![b"OK".to_vec()]);
        assert_eq!(framer.buffered_len(), 0);
    }
}
