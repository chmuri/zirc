//! Deterministic performance and memory benchmarks for `irc-proto` and `irc-core`.
//!
//! Uses only `std::time::Instant` and Linux `/proc/self/status` (`VmRSS`) —
//! zero external dependencies and zero internet access.

#![forbid(unsafe_code)]

use std::hint::black_box;
use std::time::Instant;

use irc_core::QuickSwitchKind;
use irc_core::fuzzy::{QuickSwitchCandidate, rank_quick_switch};
use irc_core::scrollback::{DEFAULT_MAX_MESSAGES, ScrollbackBuffer};
use irc_core::search::search_scrollback;
use irc_core::{CaseMapping, ChannelId, ChatMessageView, MsgId, NickKey, ServerId};
use irc_format::{ThemeId, parse_formatted};
use irc_proto::parse_raw_message;

/// Reads current resident set size (`VmRSS`) in KiB on Linux.
fn read_vm_rss_kib() -> Option<u64> {
    let status = std::fs::read_to_string("/proc/self/status").ok()?;
    for line in status.lines() {
        if let Some(rest) = line.strip_prefix("VmRSS:") {
            return rest.split_whitespace().next()?.parse().ok();
        }
    }
    None
}

fn make_message(id: u64, sender: &str, body: &str) -> ChatMessageView {
    ChatMessageView {
        id: MsgId(id),
        server_msgid: Some(format!("msg-{id}")),
        timestamp_ms: 1_700_000_000_000 + id * 1000,
        sender: sender.to_owned(),
        sender_key: NickKey::normalize(sender, CaseMapping::Rfc1459),
        sender_prefix: None,
        coalesced: false,
        kind: irc_core::coalesce::MessageKind::Chat,
        system_event: None,
        system_detail: None,
        spans: parse_formatted(body, ThemeId::ModernDark).unwrap_or_default(),
        reply_to: None,
        avatar_data_uri: None,
        nick_color_hex: None,
        delivery: None,
    }
}

#[test]
fn perf_irc_proto_parser_throughput() {
    let sample = b"@time=2026-12-19T18:00:00.000Z;msgid=abc123456789 :alice!alice@example.org PRIVMSG #zirc :\x0304Hello\x0f world check https://example.org/docs/ircv3";
    let iterations: usize = 100_000;
    let total_bytes = (sample.len() * iterations) as f64;

    let start = Instant::now();
    let mut parsed_count = 0usize;
    for _ in 0..iterations {
        let msg = parse_raw_message(black_box(sample));
        if msg.is_ok() {
            parsed_count += 1;
        }
    }
    let elapsed = start.elapsed();
    let secs = elapsed.as_secs_f64().max(1e-9);
    let lines_per_sec = parsed_count as f64 / secs;
    let mb_per_sec = (total_bytes / (1024.0 * 1024.0)) / secs;

    println!(
        "[perf] irc-proto parse: {parsed_count} lines in {elapsed:.3?} ({lines_per_sec:.0} lines/s, {mb_per_sec:.1} MiB/s)"
    );
    assert_eq!(parsed_count, iterations);
}

#[test]
fn perf_scrollback_100k_push_and_evict() {
    let mut buf = ScrollbackBuffer::new(DEFAULT_MAX_MESSAGES);
    let total: u64 = 100_000;

    // Warm up to saturation (10k messages) before measuring RSS stability.
    for i in 0..DEFAULT_MAX_MESSAGES as u64 {
        let msg = make_message(
            i,
            "alice",
            "hello \x02world\x0f https://example.org/test message",
        );
        buf.push_back(msg);
    }
    let rss_at_10k = read_vm_rss_kib();

    let start = Instant::now();
    for i in (DEFAULT_MAX_MESSAGES as u64)..total {
        let msg = make_message(
            i,
            "bob",
            "hello \x02world\x0f https://example.org/test message",
        );
        buf.push_back(msg);
    }
    let elapsed = start.elapsed();
    let rss_at_100k = read_vm_rss_kib();

    assert!(
        buf.len() <= DEFAULT_MAX_MESSAGES && buf.len() > DEFAULT_MAX_MESSAGES - 128,
        "expected bounded chunked scrollback len, got {}",
        buf.len()
    );
    let pushed = total - DEFAULT_MAX_MESSAGES as u64;
    let ops_per_sec = pushed as f64 / elapsed.as_secs_f64().max(1e-9);

    println!(
        "[perf] scrollback push+evict: {pushed} ops (total {total}, cap {DEFAULT_MAX_MESSAGES}) in {elapsed:.3?} ({ops_per_sec:.0} ops/s), chunks={}",
        buf.chunk_count()
    );
    if let (Some(r10), Some(r100)) = (rss_at_10k, rss_at_100k) {
        let delta = r100 as i64 - r10 as i64;
        println!(
            "[perf] scrollback RSS: at 10k = {r10} KiB, at 100k = {r100} KiB, delta = {delta:+} KiB"
        );
    }
}

#[test]
fn perf_bmh_search_10k() {
    let mut buf = ScrollbackBuffer::new(DEFAULT_MAX_MESSAGES);
    for i in 0..DEFAULT_MAX_MESSAGES as u64 {
        let body = if i == 42 {
            "this is the rare needle_token_xyz we are looking for in scrollback"
        } else {
            "ordinary irc chat message discussing rust, debian packaging, and ircv3 tags"
        };
        let sender = if i % 5 == 0 { "alice" } else { "bob" };
        buf.push_back(make_message(i, sender, body));
    }

    let start = Instant::now();
    let hits = search_scrollback(&buf, "needle_token_xyz", 50);
    let elapsed = start.elapsed();

    println!(
        "[perf] BMH search 10k: {} hit(s) in {elapsed:.3?}",
        hits.len()
    );
    assert_eq!(hits.len(), 1);
    #[cfg(not(debug_assertions))]
    assert!(
        elapsed.as_secs_f64() * 1000.0 < 10.0,
        "BMH search 10k exceeded 10 ms release budget: {elapsed:?}"
    );
}

#[test]
fn perf_fuzzy_quick_switch_1k() {
    let candidates: Vec<QuickSwitchCandidate> = (0..1_000u64)
        .map(|i| QuickSwitchCandidate {
            server_id: ServerId(1),
            channel_id: ChannelId(i),
            kind: QuickSwitchKind::Channel,
            label: format!("#project-channel-{i:04}"),
            server_name: "Libera".to_string(),
            unread_count: (i % 7) as u32,
            mention_count: (i % 3 == 0) as u32,
            last_activity_ms: 1_700_000_000_000 + i * 10,
        })
        .collect();

    let start = Instant::now();
    let results = rank_quick_switch("pch42", &candidates, 20);
    let elapsed = start.elapsed();

    println!(
        "[perf] Ctrl+K fuzzy 1k: {} result(s) in {elapsed:.3?}",
        results.len()
    );
    assert!(!results.is_empty());
    #[cfg(not(debug_assertions))]
    assert!(
        elapsed.as_secs_f64() * 1000.0 < 1.0,
        "Ctrl+K fuzzy 1k exceeded 1 ms release budget: {elapsed:?}"
    );
    #[cfg(debug_assertions)]
    if elapsed.as_secs_f64() * 1000.0 >= 5.0 {
        println!("[perf] NOTE: Ctrl+K fuzzy 1k in debug build took {elapsed:?}");
    }
}

#[test]
fn perf_fuzzy_quick_switch_5k() {
    let candidates: Vec<QuickSwitchCandidate> = (0..5_000u64)
        .map(|i| QuickSwitchCandidate {
            server_id: ServerId(1),
            channel_id: ChannelId(i),
            kind: QuickSwitchKind::Channel,
            label: format!("#project-channel-{i:05}"),
            server_name: "Libera".to_string(),
            unread_count: (i % 7) as u32,
            mention_count: (i % 3 == 0) as u32,
            last_activity_ms: 1_700_000_000_000 + i * 10,
        })
        .collect();

    let start = Instant::now();
    let results = rank_quick_switch("pch42", &candidates, 20);
    let elapsed = start.elapsed();

    println!(
        "[perf] Ctrl+K fuzzy 5k: {} result(s) in {elapsed:.3?}",
        results.len()
    );
    assert_eq!(results.len(), 20);
    #[cfg(not(debug_assertions))]
    assert!(
        elapsed.as_secs_f64() * 1000.0 < 5.0,
        "Ctrl+K fuzzy 5k exceeded 5 ms release budget: {elapsed:?}"
    );
}
