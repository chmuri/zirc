//! End-to-end deterministic integration tests for `irc-client` against `irc-testkit`
//! on loopback (`127.0.0.1:0` — zero internet access).

#![forbid(unsafe_code)]
#![allow(clippy::expect_used)]

use std::io::{BufRead, BufReader, Write};
use std::net::{Shutdown, TcpListener};
use std::thread;
use std::time::{Duration, Instant};

use irc_client::PlainTcpConnector;
use irc_client::cap::{CapAction, CapNegotiator, CapState};
use irc_client::rate_limit::{Priority, RateLimiter, classify_command};
use irc_client::reconnect::ReconnectBackoff;
use irc_client::sasl::{SaslAction, SaslClient, SaslCredentials, SaslMechanism};
use irc_client::session::{SessionCommand, SessionConfig, SessionEvent, SessionIo};
use irc_client::watchdog::{PingWatchdog, WatchdogAction};
use irc_proto::{FallbackEncoding, decode_bytes, parse_raw_message};
use irc_testkit::{
    FaultScenario, INVALID_UTF8_CORPUS, MockConfig, MockIrcServer, XSS_CORPUS, excessive_tags_line,
    oversized_line,
};

const IO_TIMEOUT: Duration = Duration::from_secs(2);

fn connect_session(addr: std::net::SocketAddr) -> SessionIo {
    let connector = PlainTcpConnector {
        connect_timeout: IO_TIMEOUT,
    };
    let stream = connector
        .connect_plain(addr)
        .expect("should connect to 127.0.0.1 mock server");
    stream
        .set_read_timeout(Some(Duration::from_millis(100)))
        .expect("set read timeout");
    let reader = stream.try_clone().expect("clone stream");
    SessionIo::spawn(reader, stream, SessionConfig::default())
}

fn recv_line(session: &SessionIo) -> String {
    match session
        .events()
        .recv_timeout(IO_TIMEOUT)
        .expect("expected event from session")
    {
        SessionEvent::LineReceived(line) => String::from_utf8_lossy(&line).into_owned(),
        SessionEvent::Closed(reason) => panic!("unexpected session close: {reason:?}"),
    }
}

fn send_line(session: &SessionIo, line: &str) {
    session
        .try_send(SessionCommand::SendLine(line.to_owned()))
        .expect("enqueue command");
}

#[test]
fn e2e_ircv3_cap_and_sasl_plain_handshake() {
    let server = MockIrcServer::spawn().expect("spawn mock server");
    let session = connect_session(server.addr());

    let mut cap = CapNegotiator::default();
    let sasl = SaslClient::new(
        SaslMechanism::Plain,
        Some(SaslCredentials {
            username: "alice".to_owned(),
            password: "s3cr3t".to_owned(),
        }),
        true,
    );

    let start_line = cap.start();
    send_line(&session, &start_line);

    let ls_line = recv_line(&session);
    assert!(ls_line.contains("CAP * LS :"), "got: {ls_line}");
    let ls_msg = parse_raw_message(ls_line.as_bytes()).expect("parse CAP LS");
    let caps_list = ls_msg
        .params
        .last()
        .and_then(|p| std::str::from_utf8(p).ok())
        .unwrap_or("");
    let req_frames = match cap.handle_cap("LS", false, caps_list) {
        CapAction::Send(frames) => frames,
        other => panic!("expected CapAction::Send, got {other:?}"),
    };
    for frame in &req_frames {
        send_line(&session, frame);
    }

    for _ in 0..req_frames.len() {
        let ack_line = recv_line(&session);
        assert!(ack_line.contains("CAP * ACK :"), "got: {ack_line}");
        let ack_msg = parse_raw_message(ack_line.as_bytes()).expect("parse CAP ACK");
        let ack_caps = ack_msg
            .params
            .last()
            .and_then(|p| std::str::from_utf8(p).ok())
            .unwrap_or("");
        let _ = cap.handle_cap("ACK", false, ack_caps);
    }
    assert_eq!(cap.state(), CapState::Ready);

    send_line(&session, &sasl.start());
    let challenge_line = recv_line(&session);
    assert_eq!(challenge_line, "AUTHENTICATE +");
    match sasl.handle_challenge("+") {
        SaslAction::Send(lines) => {
            for line in lines {
                send_line(&session, &line);
            }
        }
        other => panic!("expected SASL payload lines, got {other:?}"),
    }

    let rpl_900 = recv_line(&session);
    assert!(rpl_900.contains(" 900 "), "got: {rpl_900}");
    let rpl_903 = recv_line(&session);
    assert!(rpl_903.contains(" 903 "), "got: {rpl_903}");
    let msg_903 = parse_raw_message(rpl_903.as_bytes()).expect("parse 903");
    let code_903: u16 = std::str::from_utf8(msg_903.command)
        .expect("utf8 code")
        .parse()
        .expect("numeric code");
    let params_903: Vec<&str> = msg_903
        .params
        .iter()
        .filter_map(|p| std::str::from_utf8(p).ok())
        .collect();
    assert_eq!(
        sasl.handle_numeric(code_903, &params_903),
        Some(SaslAction::Succeeded)
    );

    send_line(&session, "NICK alice");
    send_line(&session, "USER alice 0 * :Alice");
    send_line(&session, "CAP END");

    let welcome = recv_line(&session);
    assert!(welcome.contains(" 001 "), "got: {welcome}");

    session.shutdown();
    server.shutdown();
}

#[test]
fn e2e_nick_in_use_433_and_sasl_failure_904() {
    // 433 Nick in use
    let server_433 = MockIrcServer::spawn_with(MockConfig {
        scenario: FaultScenario::NickInUse {
            nick: Some("alice".to_owned()),
        },
        ..MockConfig::default()
    })
    .expect("spawn 433 mock");
    let session = connect_session(server_433.addr());

    send_line(&session, "NICK alice");
    let err_433 = recv_line(&session);
    assert!(err_433.contains(" 433 "), "expected 433, got: {err_433}");

    // Retry with fallback nick succeeds
    send_line(&session, "NICK alice_");
    send_line(&session, "USER alice 0 * :Alice");
    let welcome = recv_line(&session);
    assert!(welcome.contains(" 001 "), "expected 001, got: {welcome}");
    session.shutdown();
    server_433.shutdown();

    // 904 SASL failure with sasl_required = true triggers FailedDisconnect
    let server_904 = MockIrcServer::spawn_with(MockConfig {
        scenario: FaultScenario::SaslFail,
        ..MockConfig::default()
    })
    .expect("spawn 904 mock");
    let session = connect_session(server_904.addr());
    let sasl = SaslClient::new(
        SaslMechanism::Plain,
        Some(SaslCredentials {
            username: "alice".to_owned(),
            password: "wrong".to_owned(),
        }),
        true,
    );

    send_line(&session, &sasl.start());
    let challenge = recv_line(&session);
    assert_eq!(challenge, "AUTHENTICATE +");
    match sasl.handle_challenge("+") {
        SaslAction::Send(lines) => {
            for line in lines {
                send_line(&session, &line);
            }
        }
        other => panic!("expected SASL payload, got {other:?}"),
    }

    let err_904 = recv_line(&session);
    assert!(err_904.contains(" 904 "), "expected 904, got: {err_904}");
    let msg_904 = parse_raw_message(err_904.as_bytes()).expect("parse 904");
    let code_904: u16 = std::str::from_utf8(msg_904.command)
        .expect("utf8 code")
        .parse()
        .expect("numeric code");
    let params_904: Vec<&str> = msg_904
        .params
        .iter()
        .filter_map(|p| std::str::from_utf8(p).ok())
        .collect();
    assert_eq!(
        sasl.handle_numeric(code_904, &params_904),
        Some(SaslAction::FailedDisconnect { code: 904 })
    );

    session.shutdown();
    server_904.shutdown();
}

#[test]
fn e2e_ping_pong_and_flood_priority_preempts_privmsg() {
    let mut limiter = RateLimiter::new(4, Duration::from_millis(600), 256);
    for i in 0..50 {
        let line = format!("PRIVMSG #zirc :flood message {i}");
        limiter
            .enqueue(classify_command("PRIVMSG"), line)
            .expect("enqueue privmsg");
    }
    limiter
        .enqueue(
            classify_command("PONG"),
            "PONG :urgent-keepalive".to_owned(),
        )
        .expect("enqueue pong");

    let now = Instant::now();
    let first = limiter.pop_ready(now).expect("first frame ready");
    assert_eq!(first, "PONG :urgent-keepalive");
    assert_eq!(classify_command("PONG"), Priority::Critical);

    // Verify PONG round-trips on the loopback mock server
    let server = MockIrcServer::spawn().expect("spawn mock server");
    let session = connect_session(server.addr());
    send_line(&session, "PING :check");
    let pong = recv_line(&session);
    assert!(pong.contains("PONG"), "expected PONG, got: {pong}");
    session.shutdown();
    server.shutdown();
}

#[test]
fn e2e_sudden_disconnect_and_reconnect_with_backoff() {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
    let addr = listener.local_addr().expect("local addr");

    let server_thread = thread::spawn(move || {
        // First connection: drop immediately
        let (conn1, _) = listener.accept().expect("accept 1");
        let _ = conn1.shutdown(Shutdown::Both);
        drop(conn1);

        // Second connection: complete handshake
        let (mut conn2, _) = listener.accept().expect("accept 2");
        conn2.set_read_timeout(Some(IO_TIMEOUT)).expect("timeout");
        let mut reader = BufReader::new(conn2.try_clone().expect("clone"));
        let mut line = String::new();
        reader.read_line(&mut line).expect("read JOIN");
        assert!(line.starts_with("JOIN #zirc"), "got: {line}");
        conn2
            .write_all(b":alice!u@h JOIN #zirc\r\n")
            .expect("write JOIN echo");
    });

    // Attempt 1 sees clean close
    let s1 = connect_session(addr);
    match s1.events().recv_timeout(IO_TIMEOUT).expect("close event") {
        SessionEvent::Closed(_) => {}
        other => panic!("expected Closed on sudden disconnect, got {other:?}"),
    }
    s1.shutdown();

    let mut backoff = ReconnectBackoff::with_seed(
        Duration::from_millis(1),
        Duration::from_millis(5),
        Duration::from_secs(60),
        123,
    );
    let delay = backoff.next_delay().expect("backoff delay");
    assert!(delay >= Duration::from_millis(1) && delay <= Duration::from_millis(5));

    // Attempt 2 reconnects and rejoins channel
    let s2 = connect_session(addr);
    send_line(&s2, "JOIN #zirc");
    let joined = recv_line(&s2);
    assert!(joined.contains("JOIN #zirc"), "got: {joined}");
    s2.shutdown();

    server_thread.join().expect("server thread finish");
}

#[test]
fn e2e_half_open_watchdog_timeout_triggers_reconnect() {
    let t0 = Instant::now();
    let mut watchdog =
        PingWatchdog::new(Duration::from_millis(100), Duration::from_millis(150), t0);

    assert_eq!(
        watchdog.poll(t0 + Duration::from_millis(50)),
        WatchdogAction::Idle
    );
    let action = watchdog.poll(t0 + Duration::from_millis(100));
    assert!(matches!(action, WatchdogAction::SendPing(_)));

    // No PONG arrives within 150ms
    assert_eq!(
        watchdog.poll(t0 + Duration::from_millis(249)),
        WatchdogAction::Idle
    );
    assert_eq!(
        watchdog.poll(t0 + Duration::from_millis(250)),
        WatchdogAction::TimedOut
    );
}

#[test]
fn e2e_adversarial_frames_oversized_tags_invalid_utf8_and_xss_no_panic() {
    // Oversized line (> 8192 bytes)
    let big = oversized_line(9000);
    let _ = parse_raw_message(&big);

    // Excessive tags (> 64 tags)
    let many_tags = excessive_tags_line(80);
    let _ = parse_raw_message(many_tags.as_bytes());

    // Invalid UTF-8 (including Windows-1250 sequences) decoded lossily without panic
    for raw in INVALID_UTF8_CORPUS {
        let decoded = decode_bytes(raw, FallbackEncoding::Windows1250);
        let _ = parse_raw_message(decoded.as_bytes());
    }

    // XSS corpus frames parsed cleanly without panic
    for payload in XSS_CORPUS {
        let line = format!(":evil!u@h PRIVMSG #zirc :{payload}");
        let msg =
            parse_raw_message(line.as_bytes()).expect("XSS payload should parse as plain IRC line");
        assert_eq!(msg.command, b"PRIVMSG");
    }
}
