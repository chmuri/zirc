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
        "sasl_password = \"secret\"\n",
        "= value\n",
        "# comment\n",
        "\0",
        "\"unterminated\n",
        "\r\n",
    ];

    for _ in 0..10_000 {
        let lines = rng.next_usize(10) + 1;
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
