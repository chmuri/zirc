#![forbid(unsafe_code)]

use irc_store::{SecretString, parse_config, sanitize_path_component};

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
fn fuzz_10k_mutated_configs_never_panic() {
    let mut rng = XorShift64::new(0x5EED_0006_0000_0020);
    let fragments: &[&str] = &[
        "[server]\n",
        "[global]\n",
        "theme = \"dark\"\n",
        "host = \"irc.example.org\"\n",
        "port = 6697\n",
        "port = 999999\n",
        "tls = maybe\n",
        "auto_join = [#a, #b\n",
        "auto_join = [\"#a:key\", \"#b\"]\n",
        "sasl_password = \"secret\"\n",
        "server_password = \"secret\"\n",
        "= value\n",
        "# comment\n",
        "\0",
        "\"unterminated\n",
        "\r\n",
        "[general]\nschema_version = 99\n",
        "[general]\nschema_version = nope\n",
        "[appearance]\nfont_scale = 1.5\nui_font_size = 14\n",
        "[appearance]\nfont_scale = 999\n",
        "[messages]\nhighlights = [\"a\", \"b\"]\nignored = [troll]\n",
        "[messages]\nsystem_events = \"smart\"\ncap_typing = false\n",
        "[messages]\nsystem_events = \"bogus\"\n",
        "[notifications]\nenabled = true\ndnd = false\n",
        "[shortcuts]\nopen_settings = \"Ctrl+,\"\n",
        "[history]\nretention_days = 30\n",
        "[history.network.libera]\nlogging = true\nretention_days = 7\n",
        "[privacy]\nproxy_kind = \"socks5\"\nproxy_host = \"127.0.0.1\"\nproxy_port = 1080\n",
        "[privacy]\nproxy_kind = \"http\"\nproxy_port = 0\n",
        "[privacy]\nuse_keyring = true\nsanitize = false\n",
        "[privacy]\nuse_keyring = maybe\n",
        "[server.libera]\nsecret_store = \"keyring\"\nsasl_password = \"\"\n",
        "[server.libera]\nsecret_store = \"bogus\"\n",
        "[advanced]\nraw_log = true\nlog_level = \"debug\"\n",
        "[server.libera]\nalt_nicks = [\"a\", \"b\"]\nperform = [\"JOIN #x\"]\n",
        "[server.libera]\nautoconnect = true\nreconnect = false\nbyte_limit = 400\n",
        "[server.libera]\nproxy_kind = \"http\"\nproxy_port = 8080\n",
    ];

    for _ in 0..10_000 {
        let lines = rng.next_usize(12) + 1;
        let mut cfg = String::new();
        for _ in 0..lines {
            cfg.push_str(fragments[rng.next_usize(fragments.len())]);
        }
        let _ = parse_config(&cfg);
    }
}

#[test]
fn rejects_path_traversal_and_special_names() {
    let malicious = [
        "../etc/passwd",
        "..\\windows\\system32",
        ".",
        "..",
        "a/b",
        "a\\b",
        "name\0evil",
        "",
    ];
    for name in malicious {
        assert!(
            sanitize_path_component(name).is_err(),
            "expected rejection for {name:?}"
        );
    }
    assert!(sanitize_path_component("#rust-pl").is_ok());
    assert!(sanitize_path_component("libera").is_ok());
}

#[test]
fn secret_string_debug_redaction() {
    let secret = SecretString::new("top-secret-password-123");
    let rendered = format!("{secret:?}");
    assert_eq!(rendered, "[REDACTED]");
    assert!(!rendered.contains("top-secret"));
}
