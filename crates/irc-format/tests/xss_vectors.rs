#![forbid(unsafe_code)]

use irc_format::{
    MAX_FORMAT_INPUT_LEN, ThemeId, escape_html, parse_formatted, sanitize_external_url,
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

        let theme = themes[i % themes.len()];
        if input.len() <= MAX_FORMAT_INPUT_LEN {
            let _ = parse_formatted(&input, theme);
        }
    }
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
