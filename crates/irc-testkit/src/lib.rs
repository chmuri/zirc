//! Deterministic, offline loopback IRCv3 mock server and adversarial corpus
//! (`127.0.0.1:0` only — zero internet access).

#![forbid(unsafe_code)]

pub mod corpus;
pub mod rng;
pub mod server;

pub use corpus::{
    BIDI_CORPUS, INVALID_UTF8_CORPUS, XSS_CORPUS, excessive_tags_line, oversized_line,
};
pub use rng::{SplitMix64, Xorshift64};
pub use server::{DEFAULT_CAPS, DEFAULT_SERVER_NAME, FaultScenario, MockConfig, MockIrcServer};

#[cfg(test)]
mod tests {
    use std::io::{BufRead, BufReader, Write};
    use std::net::TcpStream;
    use std::time::Duration;

    use super::*;

    fn connect(server: &MockIrcServer) -> (TcpStream, BufReader<TcpStream>) {
        let stream = TcpStream::connect(server.addr()).expect("connect to loopback mock");
        stream
            .set_read_timeout(Some(Duration::from_millis(500)))
            .expect("set read timeout");
        let reader = BufReader::new(stream.try_clone().expect("clone stream"));
        (stream, reader)
    }

    fn send(stream: &mut TcpStream, line: &str) {
        stream.write_all(line.as_bytes()).expect("write line");
        stream.write_all(b"\r\n").expect("write crlf");
        stream.flush().expect("flush");
    }

    fn read_line(reader: &mut BufReader<TcpStream>) -> String {
        let mut s = String::new();
        reader.read_line(&mut s).expect("read line");
        s.trim_end_matches(['\r', '\n']).to_owned()
    }

    #[test]
    fn spawns_and_stops_cleanly_on_loopback() {
        let server = MockIrcServer::spawn().expect("mock server should bind");
        assert!(server.addr().ip().is_loopback());
        assert_ne!(server.addr().port(), 0);
        server.shutdown();
    }

    #[test]
    fn ircv3_handshake_with_sasl_and_ping_pong() {
        let server = MockIrcServer::spawn().expect("mock server should bind");
        let (mut tx, mut rx) = connect(&server);

        send(&mut tx, "CAP LS 302");
        assert!(read_line(&mut rx).contains("CAP * LS :"));

        send(&mut tx, "CAP REQ :sasl server-time batch");
        assert!(read_line(&mut rx).contains("CAP * ACK :sasl server-time batch"));

        send(&mut tx, "AUTHENTICATE PLAIN");
        assert_eq!(read_line(&mut rx), "AUTHENTICATE +");

        send(&mut tx, "AUTHENTICATE dXNlcgB1c2VyAHBhc3M=");
        assert!(read_line(&mut rx).contains(" 900 "));
        assert!(read_line(&mut rx).contains(" 903 "));

        send(&mut tx, "NICK alice");
        send(&mut tx, "USER alice 0 * :Alice");
        send(&mut tx, "CAP END");

        for code in [" 001 ", " 002 ", " 003 ", " 004 ", " 005 "] {
            assert!(read_line(&mut rx).contains(code), "missing {code}");
        }

        send(&mut tx, "PING :tok123");
        assert!(read_line(&mut rx).contains("PONG"));

        send(&mut tx, "JOIN #zirc");
        assert!(read_line(&mut rx).contains("JOIN #zirc"));

        send(&mut tx, "CHATHISTORY LATEST #zirc * 2");
        assert!(read_line(&mut rx).starts_with("BATCH +chathistory"));
        assert!(read_line(&mut rx).contains("PRIVMSG #zirc"));
        assert!(read_line(&mut rx).contains("PRIVMSG #zirc"));
        assert_eq!(read_line(&mut rx), "BATCH -chathistory");

        send(&mut tx, "PART #zirc");
        assert!(read_line(&mut rx).contains("PART #zirc"));

        send(&mut tx, "QUIT");
        assert!(read_line(&mut rx).starts_with("ERROR :Closing Link"));

        let recorded = server.recorded_commands();
        assert!(recorded.iter().any(|c| c == "CAP LS 302"));
        assert!(recorded.iter().any(|c| c == "JOIN #zirc"));
        server.clear_recorded_commands();
        assert!(server.recorded_commands().is_empty());

        server.shutdown();
    }

    #[test]
    fn fault_nick_in_use_433_and_sasl_fail_904() {
        let server_433 = MockIrcServer::spawn_with(MockConfig {
            scenario: FaultScenario::NickInUse {
                nick: Some("alice".to_owned()),
            },
            ..MockConfig::default()
        })
        .expect("spawn 433 mock");
        let (mut tx, mut rx) = connect(&server_433);
        send(&mut tx, "NICK alice");
        assert!(read_line(&mut rx).contains(" 433 "));
        send(&mut tx, "NICK alice");
        send(&mut tx, "USER alice 0 * :Alice");
        assert!(read_line(&mut rx).contains(" 001 "));
        server_433.shutdown();

        let server_904 = MockIrcServer::spawn_with(MockConfig {
            scenario: FaultScenario::SaslFail,
            ..MockConfig::default()
        })
        .expect("spawn 904 mock");
        let (mut tx, mut rx) = connect(&server_904);
        send(&mut tx, "AUTHENTICATE PLAIN");
        assert_eq!(read_line(&mut rx), "AUTHENTICATE +");
        send(&mut tx, "AUTHENTICATE bad");
        assert!(read_line(&mut rx).contains(" 904 "));
        server_904.shutdown();
    }

    #[test]
    fn burst_10k_messages_inside_batch() {
        let server = MockIrcServer::spawn_with(MockConfig {
            scenario: FaultScenario::BurstOnJoin {
                count: 10_000,
                batched: true,
            },
            ..MockConfig::default()
        })
        .expect("spawn burst mock");
        let (mut tx, mut rx) = connect(&server);
        send(&mut tx, "NICK bob");
        send(&mut tx, "USER bob 0 * :Bob");
        for _ in 0..5 {
            let _ = read_line(&mut rx);
        }

        send(&mut tx, "JOIN #burst");
        assert!(read_line(&mut rx).contains("JOIN #burst"));
        assert_eq!(read_line(&mut rx), "BATCH +chathistory chathistory #burst");
        let mut received = 0usize;
        loop {
            let line = read_line(&mut rx);
            if line == "BATCH -chathistory" {
                break;
            }
            received += 1;
        }
        assert_eq!(received, 10_000);
        server.shutdown();
    }

    #[test]
    fn corpus_and_deterministic_rng() {
        assert!(!XSS_CORPUS.is_empty());
        assert!(!BIDI_CORPUS.is_empty());
        assert!(!INVALID_UTF8_CORPUS.is_empty());
        assert!(oversized_line(9000).len() == 9000);
        assert!(excessive_tags_line(80).starts_with('@'));

        let mut a = Xorshift64::new(42);
        let mut b = Xorshift64::new(42);
        assert_eq!(a.next_u64(), b.next_u64());
        assert_eq!(a.next_usize(100), b.next_usize(100));

        let mut data_a = b"PRIVMSG #test :hello".to_vec();
        let mut data_b = data_a.clone();
        a.mutate_bytes(&mut data_a, 5);
        b.mutate_bytes(&mut data_b, 5);
        assert_eq!(data_a, data_b);

        let mut sm1 = SplitMix64::new(7);
        let mut sm2 = SplitMix64::new(7);
        assert_eq!(sm1.next_u64(), sm2.next_u64());
    }
}
