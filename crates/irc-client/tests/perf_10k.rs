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
const MAX_BATCH_EVENTS: usize = 64;
const RSS_BUDGET_KIB: i64 = 10 * 1024;
const TIME_BUDGET: Duration = Duration::from_secs(10);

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
    let mut batched_messages = 0usize;
    let mut max_items_per_batch = 0usize;
    let mut max_events_per_batch = 0usize;

    while received < BURST_COUNT {
        match session
            .events()
            .recv_timeout(IO_TIMEOUT)
            .expect("receive burst line")
        {
            SessionEvent::LineReceived(line) => {
                let parsed = parse_raw_message(&line).expect("parse burst line");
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
                    sender_prefix: None,
                    coalesced: received > 0,
                    kind: irc_core::coalesce::MessageKind::Chat,
                    system_event: None,
                    system_detail: None,
                    spans: Vec::new(),
                    reply_to: None,
                    avatar_data_uri: None,
                    nick_color_hex: None,
                    delivery: None,
                });

                if let Some(flushed) = batcher.push(
                    BatchEvent::MessagesAppended {
                        target: "#bench".to_owned(),
                        items: vec![received.to_string()],
                    },
                    Instant::now(),
                ) {
                    batch_count += 1;
                    max_events_per_batch = max_events_per_batch.max(flushed.len());
                    let mut items_in_batch = 0usize;
                    for event in &flushed {
                        if let BatchEvent::MessagesAppended { items, .. } = event {
                            items_in_batch += items.len();
                        }
                    }
                    batched_messages += items_in_batch;
                    max_items_per_batch = max_items_per_batch.max(items_in_batch);
                }
                received += 1;
            }
            SessionEvent::Closed(reason) => {
                panic!("session closed early after {received}/{BURST_COUNT} lines: {reason:?}");
            }
        }
    }

    if !batcher.is_empty() {
        let flushed = batcher.flush();
        batch_count += 1;
        max_events_per_batch = max_events_per_batch.max(flushed.len());
        let mut items_in_batch = 0usize;
        for event in &flushed {
            if let BatchEvent::MessagesAppended { items, .. } = event {
                items_in_batch += items.len();
            }
        }
        batched_messages += items_in_batch;
        max_items_per_batch = max_items_per_batch.max(items_in_batch);
    }
    let elapsed = start.elapsed();
    let rss_after = read_vm_rss_kib();

    session.shutdown();
    server_thread.join().expect("join server thread");

    let msg_per_sec = received as f64 / elapsed.as_secs_f64().max(1e-9);
    let reduction = 100.0 * (1.0 - (batch_count as f64 / received as f64));
    println!(
        "[perf] 10k loopback burst: {received} msgs in {elapsed:.3?} ({msg_per_sec:.0} msgs/s), batches={batch_count} ({reduction:.1}% UI wake-up reduction), max_events_per_batch={max_events_per_batch}, max_items_per_batch={max_items_per_batch}, scrollback_len={}",
        scrollback.len()
    );
    if let (Some(before), Some(after)) = (rss_before, rss_after) {
        let delta = after as i64 - before as i64;
        println!("[perf] 10k RSS: before={before} KiB, after={after} KiB, delta={delta:+} KiB");
        assert!(
            delta < RSS_BUDGET_KIB,
            "10k burst RSS growth {delta:+} KiB exceeded {RSS_BUDGET_KIB} KiB budget"
        );
    }

    assert_eq!(received, BURST_COUNT);
    assert_eq!(scrollback.len(), BURST_COUNT);
    assert_eq!(
        batched_messages, BURST_COUNT,
        "batcher dropped messages: {batched_messages} of {BURST_COUNT}"
    );
    assert!(
        max_events_per_batch <= MAX_BATCH_EVENTS,
        "batch exceeded {MAX_BATCH_EVENTS} events: {max_events_per_batch}"
    );
    assert!(
        max_items_per_batch <= MAX_BATCH_EVENTS,
        "messages batch exceeded {MAX_BATCH_EVENTS} raw events: {max_items_per_batch}"
    );
    assert!(
        elapsed < TIME_BUDGET,
        "10k burst exceeded {TIME_BUDGET:?} budget: {elapsed:?}"
    );
    assert!(
        batch_count < BURST_COUNT / 10,
        "batcher did not coalesce enough: {batch_count}"
    );
}
