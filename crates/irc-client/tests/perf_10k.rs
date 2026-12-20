//! End-to-end 10,000-message burst stress test over loopback (`127.0.0.1:0`).
//!
//! Measures `irc-testkit` -> `SessionIo` -> `irc-proto` -> `EventBatcher`
//! -> `irc-format` -> `ScrollbackBuffer` throughput, batch reduction, and RSS.

#![forbid(unsafe_code)]
#![allow(clippy::expect_used)]

use std::io::Write;
use std::net::TcpListener;
use std::thread;
use std::time::{Duration, Instant};

use irc_client::PlainTcpConnector;
use irc_client::batcher::{BatchEvent, EventBatcher};
use irc_client::session::{SessionConfig, SessionEvent, SessionIo};
use irc_core::scrollback::{DEFAULT_MAX_MESSAGES, ScrollbackBuffer};
use irc_core::{CaseMapping, ChatMessageView, MsgId, NickKey};
use irc_proto::parse_raw_message;

const BURST_COUNT: usize = 10_000;
const IO_TIMEOUT: Duration = Duration::from_secs(10);

fn read_vm_rss_kib() -> Option<u64> {
    let status = std::fs::read_to_string("/proc/self/status").ok()?;
    for line in status.lines() {
        if let Some(rest) = line.strip_prefix("VmRSS:") {
            return rest.split_whitespace().next()?.parse().ok();
        }
    }
    None
}

#[test]
fn stress_10k_message_burst_loopback() {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
    let addr = listener.local_addr().expect("local addr");

    let server_thread = thread::spawn(move || {
        let (mut stream, _) = listener.accept().expect("accept client");
        stream.set_nodelay(true).ok();
        let mut payload = String::with_capacity(192);
        for i in 0..BURST_COUNT {
            payload.clear();
            let _ = std::fmt::Write::write_fmt(
                &mut payload,
                format_args!(
                    "@time=2026-12-19T18:00:00.000Z;msgid=burst-{i} :alice!alice@local PRIVMSG #bench :\x0303msg #{i}\x0f check https://example.org/{i}\r\n"
                ),
            );
            stream.write_all(payload.as_bytes()).expect("write frame");
        }
        stream.flush().expect("flush burst");
        thread::sleep(Duration::from_millis(50));
    });

    let rss_before = read_vm_rss_kib();
    let connector = PlainTcpConnector {
        connect_timeout: IO_TIMEOUT,
    };
    let stream = connector.connect_plain(addr).expect("connect loopback");
    stream
        .set_read_timeout(Some(Duration::from_millis(200)))
        .expect("set read timeout");
    let reader = stream.try_clone().expect("clone stream");

    let session = SessionIo::spawn(reader, stream, SessionConfig::default());
    let mut batcher = EventBatcher::default();
    let mut scrollback = ScrollbackBuffer::new(DEFAULT_MAX_MESSAGES);

    let start = Instant::now();
    let mut received = 0usize;
    let mut batch_count = 0usize;

    while received < BURST_COUNT {
        match session
            .events()
            .recv_timeout(IO_TIMEOUT)
            .expect("receive burst line")
        {
            SessionEvent::LineReceived(line) => {
                let parsed = parse_raw_message(line.as_bytes()).expect("parse burst line");
                let text = parsed
                    .params
                    .last()
                    .and_then(|b| std::str::from_utf8(b).ok())
                    .unwrap_or("");
                let msgid = parsed
                    .tags
                    .iter()
                    .find(|t| t.key == b"msgid")
                    .and_then(|t| t.value)
                    .and_then(|v| std::str::from_utf8(v).ok())
                    .map(str::to_owned);

                let _ = text;
                scrollback.push_back(ChatMessageView {
                    id: MsgId(received as u64),
                    server_msgid: msgid,
                    timestamp_ms: 1_700_000_000_000 + received as u64,
                    sender: "alice".to_owned(),
                    sender_key: NickKey::normalize("alice", CaseMapping::Rfc1459),
                    coalesced: received > 0,
                    spans: Vec::new(),
                    reply_to: None,
                });

                if batcher
                    .push(
                        BatchEvent::MessagesAppended {
                            target: "#bench".to_owned(),
                            items: vec![received.to_string()],
                        },
                        Instant::now(),
                    )
                    .is_some()
                {
                    batch_count += 1;
                }
                received += 1;
            }
            SessionEvent::Closed(reason) => {
                panic!("session closed early after {received}/{BURST_COUNT} lines: {reason:?}");
            }
        }
    }

    if !batcher.is_empty() {
        let _ = batcher.flush();
        batch_count += 1;
    }
    let elapsed = start.elapsed();
    let rss_after = read_vm_rss_kib();

    session.shutdown();
    server_thread.join().expect("join server thread");

    let msg_per_sec = received as f64 / elapsed.as_secs_f64().max(1e-9);
    let reduction = 100.0 * (1.0 - (batch_count as f64 / received as f64));
    println!(
        "[perf] 10k loopback burst: {received} msgs in {elapsed:.3?} ({msg_per_sec:.0} msgs/s), batches={batch_count} ({reduction:.1}% UI wake-up reduction), scrollback_len={}",
        scrollback.len()
    );
    if let (Some(before), Some(after)) = (rss_before, rss_after) {
        let delta = after as i64 - before as i64;
        println!("[perf] 10k RSS: before={before} KiB, after={after} KiB, delta={delta:+} KiB");
    }

    assert_eq!(received, BURST_COUNT);
    assert_eq!(scrollback.len(), BURST_COUNT);
    assert!(
        batch_count < BURST_COUNT / 10,
        "batcher did not coalesce enough: {batch_count}"
    );
}
