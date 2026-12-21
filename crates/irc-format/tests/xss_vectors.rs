#![forbid(unsafe_code)]

use irc_format::{
    MAX_FORMAT_INPUT_LEN, ThemeId, escape_html, parse_formatted, sanitize_external_url,
    sanitize_remote_text,
};

struct XorShift64 {
    state: u64,
}

impl XorShift64 {
    const fn new(seed: u64) -> Self {
        Self { state: seed }
    }

    fn next_u64(&mut self) -> u64 {
        let mut x = self.state;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.state = x;
        x
    }

    fn next_usize(&mut self, upper: usize) -> usize {
        if upper == 0 {
            return 0;
        }
        (self.next_u64() as usize) % upper
    }
}

#[test]
fn fuzz_20k_mutated_format_strings_escape_100_percent() {
    let mut rng = XorShift64::new(0x5EED_0006_0000_0010);
    let tokens: &[&str] = &[
        "\x02",
        "\x03",
        "\x0304,02",
        "\x04ff00aa",
        "\x0F",
        "\x11",
        "\x16",
        "\x1D",
        "\x1E",
        "\x1F",
        "<script>",
        "</script>",
        "\"onerror=\"",
        "' OR 1=1 --",
        "&",
        "javascript:alert(1)",
        "data:text/html,xss",
        "https://example.org/a",
        "http://example.org/\u{202E}evil",
        "\x1B[31m",
        "\x1B[2J",
        "\x1B]0;title\x07",
        "\x1B",
        "\u{202E}",
        "\u{2066}",
        "\x07",
        "\x7F",
        "\u{0085}",
        "\t",
        "👨‍👩‍👧‍👦",
        "❤️",
        "#chan",
        "@alice",
        "zażółć",
        "😀",
    ];
    let themes = [
        ThemeId::ModernDark,
        ThemeId::CleanLight,
        ThemeId::SoftSlate,
        ThemeId::HighContrast,
    ];

    for i in 0..20_000 {
        let count = rng.next_usize(12) + 1;
        let mut input = String::new();
        for _ in 0..count {
            input.push_str(tokens[rng.next_usize(tokens.len())]);
        }
        let escaped = escape_html(&input);
        assert!(!escaped.contains('<'));
        assert!(!escaped.contains('>'));
        assert!(!escaped.contains('"'));
        assert!(!escaped.contains('\''));

        let sanitized = sanitize_remote_text(&input);
        assert!(
            !sanitized
                .chars()
                .any(|ch| ch == '\u{1B}' || ch == '\u{07}' || ch == '\u{7F}'),
            "sanitized output kept escape/control from {input:?}"
        );
        assert!(
            !sanitized.chars().any(|ch| {
                let code = ch as u32;
                (0x80..=0x9F).contains(&code)
                    || matches!(code, 0x061C | 0x200E | 0x200F | 0x202A..=0x202E | 0x2066..=0x2069)
            }),
            "sanitized output kept C1/Bidi from {input:?}"
        );

        let theme = themes[i % themes.len()];
        if input.len() <= MAX_FORMAT_INPUT_LEN {
            if let Ok(spans) = parse_formatted(&input, theme) {
                for span in spans {
                    assert!(
                        !span.text.chars().any(|ch| {
                            let code = ch as u32;
                            code <= 0x1F
                                || code == 0x7F
                                || (0x80..=0x9F).contains(&code)
                                || matches!(
                                    code,
                                    0x061C | 0x200E | 0x200F | 0x202A..=0x202E | 0x2066..=0x2069
                                )
                        }),
                        "span kept control/Bidi from {input:?}: {:?}",
                        span.text
                    );
                }
            }
        }
    }
}

#[test]
fn ansi_control_bidi_and_emoji_vectors() {
    assert_eq!(sanitize_remote_text("\x1B[31mred\x1B[0m"), "red");
    assert_eq!(sanitize_remote_text("\x1B]0;title\x07safe"), "safe");
    assert_eq!(sanitize_remote_text("\x1B]0;title\x1B\\safe"), "safe");
    assert_eq!(sanitize_remote_text("a\u{202E}bc"), "abc");
    assert_eq!(sanitize_remote_text("a\x07b\x7Fc\u{0085}d"), "abcd");
    assert_eq!(
        sanitize_remote_text("\x02bold\x02 👨‍👩‍👧‍👦 ❤️"),
        "\x02bold\x02 👨‍👩‍👧‍👦 ❤️"
    );

    for vector in [
        "\x1B[31mred\x1B[0m",
        "\x1B]0;title\x07",
        "\x1B[2J",
        "a\u{202E}b",
        "\x07bell\u{7F}del\u{0085}c1",
    ] {
        let spans = parse_formatted(vector, ThemeId::ModernDark).expect("parse");
        let plain: String = spans.iter().map(|span| span.text.as_str()).collect();
        assert!(!plain.contains("[31m"), "leftover CSI params in {plain:?}");
        assert!(
            !plain.contains("title"),
            "leftover OSC payload in {plain:?}"
        );
        assert!(!plain.chars().any(|ch| {
            let code = ch as u32;
            ch == '\u{1B}'
                || code <= 0x1F
                || code == 0x7F
                || (0x80..=0x9F).contains(&code)
                || matches!(code, 0x061C | 0x202A..=0x202E | 0x2066..=0x2069)
        }));
    }

    let formatted =
        parse_formatted("\x1B[31m\x02bold\x02\x0F ok", ThemeId::ModernDark).expect("parse");
    assert!(
        formatted
            .iter()
            .any(|span| span.text == "bold" && span.style.bold)
    );

    let emoji = parse_formatted("👨‍👩‍👧‍👦 ❤️", ThemeId::ModernDark).expect("parse");
    let emoji_text: String = emoji.iter().map(|span| span.text.as_str()).collect();
    assert_eq!(emoji_text, "👨‍👩‍👧‍👦 ❤️");
}

#[test]
fn additional_ansi_control_and_bidi_vectors_are_sanitized() {
    assert_eq!(sanitize_remote_text("\x1BP1;2|dcs\x1B\\safe"), "safe");
    assert_eq!(sanitize_remote_text("\x1B_payload\x1B\\safe"), "safe");
    assert_eq!(sanitize_remote_text("\x1B^pm\x1B\\safe"), "safe");
    assert_eq!(sanitize_remote_text("\x1BXsos\x1B\\safe"), "safe");
    assert_eq!(sanitize_remote_text("\x1B(Bascii"), "ascii");
    assert_eq!(sanitize_remote_text("a\tb\r\nc"), "a b  c");
    assert_eq!(sanitize_remote_text("trailing\x1B"), "trailing");
    assert_eq!(
        sanitize_remote_text("a\u{061C}b\u{200E}c\u{200F}d\u{2066}e\u{2069}f"),
        "abcdef"
    );
    assert_eq!(
        sanitize_remote_text("\x00\x01\x02keep\x0F\x7F\u{009F}ok"),
        "\x02keep\x0Fok"
    );
}

#[test]
fn xss_and_bidi_url_vectors_are_rejected() {
    let bad_urls = [
        "javascript:alert(1)",
        "JAVASCRIPT:alert(1)",
        "data:text/html;base64,PHNjcmlwdD4=",
        "vbscript:msgbox(1)",
        "file:///etc/passwd",
        "https://example.org/\u{202E}exe",
        "https://example.org/\u{2066}bidi",
        "https://example.org/\u{2069}bidi",
        "https://example.org/\x00null",
        "https://example.org/a b",
    ];
    for url in bad_urls {
        assert_eq!(sanitize_external_url(url), None, "must reject {url:?}");
    }

    assert_eq!(
        sanitize_external_url("https://example.org/ok"),
        Some("https://example.org/ok")
    );
}
