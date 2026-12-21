//! Deterministic performance test for a 5,000-member `NAMES` burst through the engine.
//!
//! Measures loopback delivery (`irc-testkit` NAMES chunks -> `irc-proto` ->
//! `irc-client` coordinator -> `Event::MembersDelta`), event batch bounds,
//! member completeness, and RSS growth. Zero external dependencies and zero
//! internet access (`127.0.0.1:0` only).

#![forbid(unsafe_code)]
#![allow(clippy::expect_used)]

use std::collections::{HashSet, VecDeque};
use std::time::{Duration, Instant};

use irc_client::transport::TlsMode;
use irc_client::{Engine, EngineConfig, EngineServerConfig};
use irc_core::{Command, ConnectionState, Event, ServerId};
use irc_testkit::{MockConfig, MockIrcServer};

const MEMBER_COUNT: usize = 5_000;
const NAMES_PER_LINE: usize = 200;
const MAX_BATCH_EVENTS: usize = 64;
const TIMEOUT: Duration = Duration::from_secs(10);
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

fn server_config(id: u32, port: u16, nick: &str) -> EngineServerConfig {
    EngineServerConfig::new(
        ServerId(id),
        "127.0.0.1",
        port,
        TlsMode::PlainLoopback,
        nick,
    )
}

fn next_event(engine: &Engine, pending: &mut VecDeque<Event>, timeout: Duration) -> Option<Event> {
    if let Some(event) = pending.pop_front() {
        return Some(event);
    }
    let batch = engine.events().recv_timeout(timeout).ok()?;
    pending.extend(batch.events);
    pending.pop_front()
}

fn wait_registered(engine: &Engine, server_id: ServerId, pending: &mut VecDeque<Event>) {
    engine
        .try_send(Command::ConnectServer { server_id })
        .expect("enqueue ConnectServer");
    let deadline = Instant::now() + TIMEOUT;
    loop {
        let remaining = deadline
            .checked_duration_since(Instant::now())
            .expect("timed out waiting for Registered");
        match next_event(engine, pending, remaining) {
            Some(Event::ServerStateChanged {
                server_id: id,
                state: ConnectionState::Registered { .. },
            }) if id == server_id => return,
            Some(_) => {}
            None => panic!("timed out waiting for engine registration"),
        }
    }
}

/// Builds a chunked `NAMES` reply (`353`/`366`) spanning 5,000 members.
fn names_post_join_lines(channel: &str) -> Vec<String> {
    let mut lines = Vec::with_capacity(MEMBER_COUNT / NAMES_PER_LINE + 2);
    let mut chunk: Vec<String> = Vec::with_capacity(NAMES_PER_LINE);
    let flush = |chunk: &mut Vec<String>, lines: &mut Vec<String>| {
        if !chunk.is_empty() {
            lines.push(format!(
                ":mock.zirc.local 353 alice = {channel} :{}",
                chunk.join(" ")
            ));
            chunk.clear();
        }
    };
    for i in 0..MEMBER_COUNT {
        let token = if i % 50 == 0 {
            format!("@user{i:04}")
        } else if i % 25 == 0 {
            format!("+user{i:04}")
        } else {
            format!("user{i:04}")
        };
        chunk.push(token);
        if chunk.len() == NAMES_PER_LINE {
            flush(&mut chunk, &mut lines);
        }
    }
    flush(&mut chunk, &mut lines);
    lines.push(format!(
        ":mock.zirc.local 366 alice {channel} :End of /NAMES list"
    ));
    lines
}

#[test]
fn engine_names_5000_batched_without_member_loss() {
    let channel = "#big";
    let server = MockIrcServer::spawn_with(MockConfig {
        post_join_lines: names_post_join_lines(channel),
        ..MockConfig::default()
    })
    .expect("spawn mock server");
    let server_id = ServerId(91);
    let engine = Engine::spawn(
        EngineConfig::default(),
        vec![server_config(91, server.addr().port(), "alice")],
    )
    .expect("spawn engine");
    let mut pending = VecDeque::new();
    wait_registered(&engine, server_id, &mut pending);

    let rss_before = read_vm_rss_kib();
    let start = Instant::now();
    engine
        .try_send(Command::JoinChannel {
            server_id,
            name: channel.to_owned(),
            key: None,
        })
        .expect("enqueue JoinChannel");

    let mut batch_count = 0usize;
    let mut event_count = 0usize;
    let mut max_events_per_batch = 0usize;
    let mut members_delta_events = 0usize;
    let mut names_delta_events = 0usize;
    let mut added_nicks: HashSet<String> = HashSet::new();
    let deadline = Instant::now() + TIMEOUT;
    'outer: loop {
        let remaining = deadline
            .checked_duration_since(Instant::now())
            .expect("timed out waiting for MembersDelta");
        let batch = engine
            .events()
            .recv_timeout(remaining)
            .expect("receive engine batch");
        batch_count += 1;
        event_count += batch.events.len();
        max_events_per_batch = max_events_per_batch.max(batch.events.len());
        for event in batch.events {
            if let Event::MembersDelta {
                server_id: id,
                added,
                removed,
                updated,
                ..
            } = event
            {
                if id == server_id
                    && (!added.is_empty() || !removed.is_empty() || !updated.is_empty())
                {
                    members_delta_events += 1;
                    if added.len() == MEMBER_COUNT {
                        names_delta_events += 1;
                        for member in &added {
                            added_nicks.insert(member.nick.clone());
                        }
                        break 'outer;
                    }
                }
            }
        }
    }
    let elapsed = start.elapsed();
    let rss_after = read_vm_rss_kib();

    engine.shutdown();

    println!(
        "[perf] NAMES 5000: {} members in {elapsed:.3?}, batches={batch_count}, events={event_count}, max_events_per_batch={max_events_per_batch}, members_delta_events={members_delta_events}, names_delta_events={names_delta_events}",
        added_nicks.len()
    );
    if let (Some(before), Some(after)) = (rss_before, rss_after) {
        let delta = after as i64 - before as i64;
        println!(
            "[perf] NAMES 5000 RSS: before={before} KiB, after={after} KiB, delta={delta:+} KiB"
        );
        assert!(
            delta < RSS_BUDGET_KIB,
            "NAMES 5000 RSS growth {delta:+} KiB exceeded {RSS_BUDGET_KIB} KiB budget"
        );
    }

    assert!(
        max_events_per_batch <= MAX_BATCH_EVENTS,
        "engine event batch exceeded {MAX_BATCH_EVENTS} events: {max_events_per_batch}"
    );
    assert_eq!(
        names_delta_events, 1,
        "NAMES 5000 should emit a single aggregated MembersDelta"
    );
    assert_eq!(
        added_nicks.len(),
        MEMBER_COUNT,
        "duplicate or missing unique nicks in MembersDelta"
    );
    for i in 0..MEMBER_COUNT {
        let expected = format!("user{i:04}");
        assert!(
            added_nicks.contains(&expected),
            "expected member {expected} in MembersDelta"
        );
    }
    assert!(
        elapsed < TIME_BUDGET,
        "NAMES 5000 exceeded {TIME_BUDGET:?} budget: {elapsed:?}"
    );
}
