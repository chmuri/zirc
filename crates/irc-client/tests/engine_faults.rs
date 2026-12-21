//! Deterministic offline fault-scenario tests for the engine coordinator
//! against `irc-testkit` on loopback (`127.0.0.1:0` — zero internet access).
//!
//! Covers: `433` nickname in use, `904` SASL failure without reconnect loop,
//! ping watchdog timeout with reconnect attempt escalation, abrupt server drop
//! with automatic reconnect, 10k join burst bounds/RSS, and prompt shutdown
//! after a fault.

#![forbid(unsafe_code)]
#![allow(clippy::expect_used)]

use std::collections::VecDeque;
use std::thread;
use std::time::{Duration, Instant};

use irc_client::transport::TlsMode;
use irc_client::{Engine, EngineConfig, EngineServerConfig};
use irc_core::{
    Command, ConnectionState, DisconnectReason, Event, NoticeSeverity, ServerId, SuggestedAction,
};
use irc_testkit::{FaultScenario, MockConfig, MockIrcServer};

const TIMEOUT: Duration = Duration::from_secs(5);
const MIN_RECONNECT_MS: u64 = 1_000;
const MAX_RECONNECT_MS: u64 = 60_000;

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

fn wait_for<F>(
    engine: &Engine,
    pending: &mut VecDeque<Event>,
    timeout: Duration,
    mut predicate: F,
) -> Option<Event>
where
    F: FnMut(&Event) -> bool,
{
    let deadline = Instant::now() + timeout;
    loop {
        let remaining = deadline.checked_duration_since(Instant::now())?;
        match next_event(engine, pending, remaining) {
            Some(event) if predicate(&event) => return Some(event),
            Some(_) => {}
            None => return None,
        }
    }
}

fn wait_for_condition<F>(timeout: Duration, mut predicate: F) -> bool
where
    F: FnMut() -> bool,
{
    let deadline = Instant::now() + timeout;
    loop {
        if predicate() {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        thread::sleep(Duration::from_millis(10));
    }
}

fn connect(engine: &Engine, server_id: ServerId) {
    engine
        .try_send(Command::ConnectServer { server_id })
        .expect("enqueue ConnectServer");
}

fn wait_registered(engine: &Engine, pending: &mut VecDeque<Event>, server_id: ServerId) {
    wait_for(engine, pending, TIMEOUT, |event| {
        matches!(
            event,
            Event::ServerStateChanged {
                server_id: id,
                state: ConnectionState::Registered { .. },
            } if *id == server_id
        )
    })
    .expect("engine should reach Registered");
}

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
fn fault_nick_in_use_emits_alternate_nick_notice() {
    let server = MockIrcServer::spawn_with(MockConfig {
        scenario: FaultScenario::NickInUse {
            nick: Some("alice".to_owned()),
        },
        ..MockConfig::default()
    })
    .expect("spawn mock server with NickInUse");

    let engine = Engine::spawn(
        EngineConfig::default(),
        vec![server_config(11, server.addr().port(), "alice")],
    )
    .expect("spawn engine coordinator");
    let mut pending = VecDeque::new();
    connect(&engine, ServerId(11));

    let event = wait_for(&engine, &mut pending, TIMEOUT, |event| {
        matches!(
            event,
            Event::UserFriendlyNotice {
                server_id: Some(ServerId(11)),
                action: Some(SuggestedAction::UseAlternateNick(nick)),
                ..
            } if nick == "alice_"
        )
    })
    .expect("433 should emit a notice with UseAlternateNick(alice_)");

    match event {
        Event::UserFriendlyNotice {
            server_id,
            severity,
            title,
            body,
            action,
            notice_code: _,
        } => {
            assert_eq!(server_id, Some(ServerId(11)));
            assert_eq!(severity, NoticeSeverity::Warning);
            assert_eq!(title, "Nickname 'alice' is already in use");
            assert!(body.contains("alternative"), "unexpected body: {body}");
            assert_eq!(
                action,
                Some(SuggestedAction::UseAlternateNick("alice_".to_owned()))
            );
        }
        other => panic!("unexpected event: {other:?}"),
    }

    assert!(
        server
            .recorded_commands()
            .iter()
            .any(|line| line == "NICK alice"),
        "client must have requested the configured nickname"
    );

    engine.shutdown();
    server.shutdown();
}

#[test]
fn fault_sasl_failure_notice_edit_credentials_without_reconnect_loop() {
    let server = MockIrcServer::spawn_with(MockConfig {
        scenario: FaultScenario::SaslFail,
        ..MockConfig::default()
    })
    .expect("spawn mock server with SaslFail");

    let engine = Engine::spawn(
        EngineConfig::default(),
        vec![server_config(12, server.addr().port(), "alice").with_sasl("alice", "wrong-secret")],
    )
    .expect("spawn engine coordinator");
    let mut pending = VecDeque::new();
    connect(&engine, ServerId(12));

    let notice = wait_for(&engine, &mut pending, TIMEOUT, |event| {
        matches!(
            event,
            Event::UserFriendlyNotice {
                server_id: Some(ServerId(12)),
                action: Some(SuggestedAction::EditCredentials(ServerId(12))),
                ..
            }
        )
    })
    .expect("904 should emit a notice with EditCredentials(12)");
    match notice {
        Event::UserFriendlyNotice {
            severity,
            title,
            body,
            action,
            ..
        } => {
            assert_eq!(severity, NoticeSeverity::Error);
            assert!(title.contains("SASL"), "unexpected title: {title}");
            assert!(body.contains("credentials"), "unexpected body: {body}");
            assert_eq!(action, Some(SuggestedAction::EditCredentials(ServerId(12))));
        }
        other => panic!("unexpected event: {other:?}"),
    }

    wait_for(&engine, &mut pending, TIMEOUT, |event| {
        matches!(
            event,
            Event::ServerStateChanged {
                server_id: ServerId(12),
                state: ConnectionState::Disconnected {
                    reason: Some(DisconnectReason::SaslFailed),
                },
            }
        )
    })
    .expect("SASL failure should transition to Disconnected(SaslFailed)");

    // Observe the event stream for a grace window: permanent pause means no
    // Reconnecting/Connecting/Registered state must appear.
    let deadline = Instant::now() + Duration::from_millis(350);
    while let Some(remaining) = deadline.checked_duration_since(Instant::now()) {
        match next_event(&engine, &mut pending, remaining) {
            Some(Event::ServerStateChanged {
                state:
                    ConnectionState::Reconnecting { .. }
                    | ConnectionState::Connecting { .. }
                    | ConnectionState::Registered { .. },
                ..
            }) => panic!("SASL failure must not trigger an automatic reconnect"),
            Some(_) => {}
            None => break,
        }
    }

    let cap_ls_count = server
        .recorded_commands()
        .iter()
        .filter(|line| line.as_str() == "CAP LS 302")
        .count();
    assert_eq!(
        cap_ls_count, 1,
        "SASL failure must not create another connection attempt"
    );
    assert!(
        !server
            .recorded_commands()
            .iter()
            .any(|line| line.contains("wrong-secret")),
        "SASL password must never be sent in plaintext"
    );

    engine.shutdown();
    server.shutdown();
}

#[test]
fn fault_ignored_ping_timeout_reconnects_with_incrementing_attempts() {
    let server = MockIrcServer::spawn_with(MockConfig {
        scenario: FaultScenario::IgnorePing,
        ..MockConfig::default()
    })
    .expect("spawn mock server with IgnorePing");

    let engine_config = EngineConfig {
        ping_idle_interval: Duration::from_millis(50),
        ping_timeout: Duration::from_millis(120),
        ..EngineConfig::default()
    };
    let engine = Engine::spawn(
        engine_config,
        vec![server_config(13, server.addr().port(), "alice")],
    )
    .expect("spawn engine coordinator");
    let mut pending = VecDeque::new();
    connect(&engine, ServerId(13));
    wait_registered(&engine, &mut pending, ServerId(13));

    let first = wait_for(&engine, &mut pending, TIMEOUT, |event| {
        matches!(
            event,
            Event::ServerStateChanged {
                server_id: ServerId(13),
                state: ConnectionState::Reconnecting {
                    last_error: DisconnectReason::PingTimeout,
                    ..
                },
            }
        )
    })
    .expect("watchdog timeout should emit Reconnecting(PingTimeout)");
    let (first_attempt, first_delay_ms) = match first {
        Event::ServerStateChanged {
            state:
                ConnectionState::Reconnecting {
                    attempt,
                    next_retry_ms,
                    last_error: DisconnectReason::PingTimeout,
                },
            ..
        } => {
            assert_eq!(attempt, 2, "first reconnect attempt should be numbered 2");
            assert!(
                (MIN_RECONNECT_MS..=MAX_RECONNECT_MS).contains(&next_retry_ms),
                "unexpected first backoff delay: {next_retry_ms}"
            );
            (attempt, next_retry_ms)
        }
        other => panic!("unexpected event: {other:?}"),
    };

    wait_for(&engine, &mut pending, TIMEOUT, |event| {
        matches!(
            event,
            Event::ServerStateChanged {
                server_id: ServerId(13),
                state: ConnectionState::Connecting { attempt, .. },
            } if *attempt == 2
        )
    })
    .expect("engine should retry the connection after the scheduled delay");
    wait_registered(&engine, &mut pending, ServerId(13));

    let second = wait_for(&engine, &mut pending, TIMEOUT, |event| {
        matches!(
            event,
            Event::ServerStateChanged {
                server_id: ServerId(13),
                state: ConnectionState::Reconnecting {
                    last_error: DisconnectReason::PingTimeout,
                    ..
                },
            }
        )
    })
    .expect("second watchdog timeout should emit another Reconnecting(PingTimeout)");
    match second {
        Event::ServerStateChanged {
            state:
                ConnectionState::Reconnecting {
                    attempt,
                    next_retry_ms,
                    last_error: DisconnectReason::PingTimeout,
                },
            ..
        } => {
            assert_eq!(
                attempt,
                first_attempt + 1,
                "reconnect attempt counter should increment"
            );
            assert!(
                (MIN_RECONNECT_MS..=MAX_RECONNECT_MS).contains(&next_retry_ms),
                "unexpected second backoff delay: {next_retry_ms}"
            );
            // Decorrelated jitter expands the upper bound with each attempt; the
            // per-attempt draw is not guaranteed strictly monotonic, but the
            // second draw must stay inside the wider [min, min(first*3, max)] window.
            assert!(
                next_retry_ms <= first_delay_ms.saturating_mul(3).max(MIN_RECONNECT_MS)
                    || next_retry_ms == MIN_RECONNECT_MS
            );
        }
        other => panic!("unexpected event: {other:?}"),
    }

    let cap_ls_count = server
        .recorded_commands()
        .iter()
        .filter(|line| line.as_str() == "CAP LS 302")
        .count();
    assert!(
        cap_ls_count >= 2,
        "reconnect should establish a fresh connection, seen {cap_ls_count} handshakes"
    );

    engine.shutdown();
    server.shutdown();
}

#[test]
fn fault_drop_after_lines_reconnects_to_registered() {
    // Six client lines let the initial handshake complete (5 lines) and make
    // the next command (JOIN) trigger the abrupt close.
    let server = MockIrcServer::spawn_with(MockConfig {
        scenario: FaultScenario::DropAfterLines(6),
        ..MockConfig::default()
    })
    .expect("spawn mock server with DropAfterLines");

    let engine = Engine::spawn(
        EngineConfig::default(),
        vec![server_config(14, server.addr().port(), "alice")],
    )
    .expect("spawn engine coordinator");
    let mut pending = VecDeque::new();
    connect(&engine, ServerId(14));
    wait_registered(&engine, &mut pending, ServerId(14));

    engine
        .try_send(Command::JoinChannel {
            server_id: ServerId(14),
            name: "#drop".to_owned(),
            key: None,
        })
        .expect("enqueue JoinChannel to trigger server drop");

    let reconnecting = wait_for(&engine, &mut pending, TIMEOUT, |event| {
        matches!(
            event,
            Event::ServerStateChanged {
                server_id: ServerId(14),
                state: ConnectionState::Reconnecting {
                    last_error: DisconnectReason::ServerClosed(_),
                    ..
                },
            }
        )
    })
    .expect("abrupt server close should emit Reconnecting(ServerClosed)");
    match reconnecting {
        Event::ServerStateChanged {
            state:
                ConnectionState::Reconnecting {
                    attempt,
                    next_retry_ms,
                    last_error: DisconnectReason::ServerClosed(reason),
                },
            ..
        } => {
            assert_eq!(attempt, 2);
            assert!(
                (MIN_RECONNECT_MS..=MAX_RECONNECT_MS).contains(&next_retry_ms),
                "unexpected backoff delay: {next_retry_ms}"
            );
            assert!(
                reason.contains("closed"),
                "unexpected close reason: {reason}"
            );
        }
        other => panic!("unexpected event: {other:?}"),
    }

    wait_for(&engine, &mut pending, TIMEOUT, |event| {
        matches!(
            event,
            Event::ServerStateChanged {
                server_id: ServerId(14),
                state: ConnectionState::Connecting { attempt, .. },
            } if *attempt >= 2
        )
    })
    .expect("engine should automatically attempt a second connection");
    wait_registered(&engine, &mut pending, ServerId(14));

    assert!(
        wait_for_condition(Duration::from_secs(2), || {
            server
                .recorded_commands()
                .iter()
                .filter(|line| line.as_str() == "CAP LS 302")
                .count()
                >= 2
        }),
        "reconnect should send CAP LS 302 on the new connection"
    );

    engine.shutdown();
    server.shutdown();
}

#[test]
fn fault_burst_10k_keeps_all_messages_batches_and_rss_bounded() {
    let server = MockIrcServer::spawn_with(MockConfig {
        scenario: FaultScenario::BurstOnJoin {
            count: 10_000,
            batched: true,
        },
        ..MockConfig::default()
    })
    .expect("spawn mock server with BurstOnJoin");

    let engine = Engine::spawn(
        EngineConfig::default(),
        vec![server_config(15, server.addr().port(), "alice")],
    )
    .expect("spawn engine coordinator");
    let mut pending = VecDeque::new();
    connect(&engine, ServerId(15));
    wait_registered(&engine, &mut pending, ServerId(15));

    let rss_before = read_vm_rss_kib();
    let started = Instant::now();
    engine
        .try_send(Command::JoinChannel {
            server_id: ServerId(15),
            name: "#bench".to_owned(),
            key: None,
        })
        .expect("enqueue JoinChannel");

    let mut total_messages = 0usize;
    let mut max_events_per_batch = 0usize;
    let deadline = started + Duration::from_secs(10);
    while total_messages < 10_000 {
        let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
            panic!("timed out after {total_messages} messages");
        };
        match pending.pop_front() {
            Some(Event::HistoryWindowLoaded { messages, .. }) => {
                total_messages += messages.len();
                continue;
            }
            Some(_) => continue,
            None => {}
        }
        let batch = engine
            .events()
            .recv_timeout(remaining)
            .expect("receive batch while draining 10k burst");
        max_events_per_batch = max_events_per_batch.max(batch.events.len());
        assert!(
            batch.events.len() <= 64,
            "EventBatch exceeded 64 events: {}",
            batch.events.len()
        );
        pending.extend(batch.events);
        if let Some(Event::HistoryWindowLoaded { messages, .. }) = pending.pop_front() {
            total_messages += messages.len();
        }
    }
    let elapsed = started.elapsed();
    let rss_after = read_vm_rss_kib();

    assert_eq!(
        total_messages, 10_000,
        "all burst messages must be delivered"
    );
    assert!(
        max_events_per_batch <= 64,
        "EventBatch exceeded 64 events: {max_events_per_batch}"
    );
    assert!(
        elapsed < Duration::from_secs(10),
        "10k burst exceeded 10 s budget: {elapsed:?}"
    );
    let rss_delta = match (rss_before, rss_after) {
        (Some(before), Some(after)) => Some(after as i64 - before as i64),
        _ => None,
    };
    println!(
        "[engine_faults] 10k burst: {total_messages} msgs in {elapsed:.3?}, max_events_per_batch={max_events_per_batch}, rss_delta={rss_delta:?} KiB"
    );
    if let Some(delta_kib) = rss_delta {
        // Engine-level messages carry rich payloads (spans, nick color, SVG
        // avatar data URI), so a full 10k scrollback costs ~2 KiB/message
        // (~21 MiB measured). The budget below still guards against unbounded
        // growth or dropped-batch accumulation (the existing perf_10k.rs
        // fixture uses empty spans and retains its tighter +10 MiB budget).
        const MAX_RSS_DELTA_KIB: i64 = 32 * 1024;
        assert!(
            delta_kib < MAX_RSS_DELTA_KIB,
            "10k burst RSS delta exceeded 32 MiB: {delta_kib:+} KiB ({rss_before:?} -> {rss_after:?})"
        );
    }

    engine.shutdown();
    server.shutdown();
}

#[test]
fn shutdown_after_fault_joins_threads_promptly() {
    let server = MockIrcServer::spawn_with(MockConfig {
        scenario: FaultScenario::DropAfterLines(6),
        ..MockConfig::default()
    })
    .expect("spawn mock server with DropAfterLines");

    let engine = Engine::spawn(
        EngineConfig::default(),
        vec![server_config(16, server.addr().port(), "alice")],
    )
    .expect("spawn engine coordinator");
    let mut pending = VecDeque::new();
    connect(&engine, ServerId(16));
    wait_registered(&engine, &mut pending, ServerId(16));

    engine
        .try_send(Command::JoinChannel {
            server_id: ServerId(16),
            name: "#shutdown".to_owned(),
            key: None,
        })
        .expect("enqueue JoinChannel to trigger server drop");
    wait_for(&engine, &mut pending, TIMEOUT, |event| {
        matches!(
            event,
            Event::ServerStateChanged {
                server_id: ServerId(16),
                state: ConnectionState::Reconnecting { .. },
            }
        )
    })
    .expect("server drop should schedule a reconnect before shutdown");

    let started = Instant::now();
    engine.shutdown();
    let elapsed = started.elapsed();
    assert!(
        elapsed < Duration::from_secs(2),
        "shutdown after fault should join promptly, took {elapsed:?}"
    );

    server.shutdown();
}
