#![forbid(unsafe_code)]

use irc_proto::{
    FallbackEncoding, LineFramer, MAX_LINE_LEN, MAX_PARAMS, MAX_TAGS, ProtoError,
    parse_raw_message, validate_frame_bounds, validate_wire_token,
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

    fn fill_bytes(&mut self, buf: &mut [u8]) {
        for b in buf.iter_mut() {
            *b = (self.next_u64() & 0xFF) as u8;
        }
    }
}

#[test]
fn fuzz_50k_mutated_frames_never_panic_and_respect_limits() {
    let mut rng = XorShift64::new(0x5EED_0006_0000_0001);
    let alphabet: &[u8] = b"@:; =+\\abcdefghijklmnopqrstuvwxyz0123456789\r\n\0\x01\x7F\xC3\xF0\xFF";

    for i in 0..50_000 {
        let len = match i % 20 {
            0 => 0,
            1 => 1,
            2 => rng.next_usize(16),
            3 => MAX_LINE_LEN + rng.next_usize(64) + 1,
            _ => rng.next_usize(512),
        };
        let mut frame = vec![0u8; len];
        if i % 3 == 0 {
            for b in &mut frame {
                *b = alphabet[rng.next_usize(alphabet.len())];
            }
        } else {
            rng.fill_bytes(&mut frame);
        }

        if len > MAX_LINE_LEN {
            assert!(matches!(
                validate_frame_bounds(&frame),
                Err(ProtoError::LineTooLong { .. })
            ));
        }

        if let Ok(parsed) = parse_raw_message(&frame) {
            assert!(parsed.tags.len() <= MAX_TAGS);
            assert!(parsed.params.len() <= MAX_PARAMS);
            let _ = parsed.to_owned_message(FallbackEncoding::Utf8Lossy);
        }
    }
}

#[test]
fn rejects_oversized_64kib_and_500_tags() {
    let oversized = vec![b'A'; 65_536];
    assert!(matches!(
        parse_raw_message(&oversized),
        Err(ProtoError::LineTooLong { .. })
    ));

    let mut many_tags = String::from("@");
    for i in 0..500 {
        if i > 0 {
            many_tags.push(';');
        }
        many_tags.push_str(&format!("k{i}=v"));
    }
    many_tags.push_str(" PING :1");
    assert!(matches!(
        parse_raw_message(many_tags.as_bytes()),
        Err(ProtoError::TooManyTags { .. } | ProtoError::LineTooLong { .. })
    ));

    // Empty prefix / bare colon / CRLF injection
    assert!(parse_raw_message(b": ").is_err());
    assert!(parse_raw_message(b"").is_err());
    assert!(validate_wire_token("NICK a\r\nQUIT").is_err());
    assert!(validate_wire_token("PRIVMSG #a :hi\0").is_err());
}

#[test]
fn line_framer_bounds_buffer_under_random_chunks() {
    let mut rng = XorShift64::new(0x5EED_0006_0000_0002);
    let mut framer = LineFramer::new(1024);
    let mut chunk = vec![0u8; 256];

    for _ in 0..2_000 {
        let len = rng.next_usize(chunk.len() + 1);
        rng.fill_bytes(&mut chunk[..len]);
        let lines = framer.push(&chunk[..len]);
        for line in lines {
            assert!(line.len() <= 1024);
        }
        assert!(framer.buffered_len() <= 1024);
    }
}
