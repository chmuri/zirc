//! Deterministic offline lifecycle tests for the engine coordinator thread
//! against `irc-testkit` on loopback (`127.0.0.1:0` — zero internet access).

#![forbid(unsafe_code)]
#![allow(clippy::expect_used)]

use std::collections::VecDeque;
use std::thread;
use std::time::{Duration, Instant};

use irc_client::transport::TlsMode;
use irc_client::{Engine, EngineConfig, EngineServerConfig};
use irc_core::{Command, ConnectionState, DisconnectReason, Event, ServerId, SuggestedAction};
use irc_testkit::{FaultScenario, MockConfig, MockIrcServer};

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

#[test]
fn engine_full_connect_cap_sasl_registration_cycle() {
    let server = MockIrcServer::spawn().expect("spawn mock server");
    let config = server_config(1, server.addr().port(), "alice").with_sasl("alice", "s3cr3t");

    let engine = Engine::spawn(EngineConfig::default(), vec![config])
        .expect("engine coordinator should spawn");
    let mut pending = VecDeque::new();

    engine
        .try_send(Command::ConnectServer {
            server_id: ServerId(1),
        })
        .expect("enqueue ConnectServer");

    let event = wait_for(&engine, &mut pending, Duration::from_secs(5), |event| {
        matches!(
            event,
            Event::ServerStateChanged {
                server_id: ServerId(1),
                state: ConnectionState::Registered { current_nick, .. },
            } if current_nick == "alice"
        )
    })
    .expect("engine should reach Registered after CAP + SASL + 001");
    assert!(matches!(
        event,
        Event::ServerStateChanged {
            state: ConnectionState::Registered { .. },
            ..
        }
    ));

    let recorded = server.recorded_commands();
    assert!(
        recorded.iter().any(|line| line == "CAP LS 302"),
        "missing CAP LS 302: {recorded:?}"
    );
    assert!(
        recorded
            .iter()
            .any(|line| line.starts_with("CAP REQ :") && line.contains("sasl")),
        "missing CAP REQ with sasl: {recorded:?}"
    );
    assert!(
        recorded.iter().any(|line| line == "NICK alice"),
        "missing NICK: {recorded:?}"
    );
    assert!(
        recorded.iter().any(|line| line == "USER alice 0 * :alice"),
        "missing USER: {recorded:?}"
    );
    assert!(
        recorded.iter().any(|line| line == "AUTHENTICATE PLAIN"),
        "missing AUTHENTICATE PLAIN: {recorded:?}"
    );
    assert!(
        recorded
            .iter()
            .any(|line| line.starts_with("AUTHENTICATE ") && line != "AUTHENTICATE PLAIN"),
        "missing AUTHENTICATE payload chunk: {recorded:?}"
    );
    assert!(
        recorded.iter().any(|line| line == "CAP END"),
        "missing CAP END: {recorded:?}"
    );
    assert!(
        !recorded.iter().any(|line| line.contains("s3cr3t")),
        "SASL password must never appear on the wire in plaintext"
    );

    engine.shutdown();
    server.shutdown();
}

#[test]
fn engine_nick_in_use_emits_alternate_nick_notice() {
    let server = MockIrcServer::spawn_with(MockConfig {
        scenario: FaultScenario::NickInUse {
            nick: Some("alice".to_owned()),
        },
        ..MockConfig::default()
    })
    .expect("spawn mock server with NickInUse");

    let config = server_config(2, server.addr().port(), "alice");
    let engine = Engine::spawn(EngineConfig::default(), vec![config])
        .expect("engine coordinator should spawn");
    let mut pending = VecDeque::new();

    engine
        .try_send(Command::ConnectServer {
            server_id: ServerId(2),
        })
        .expect("enqueue ConnectServer");

    let event = wait_for(&engine, &mut pending, Duration::from_secs(5), |event| {
        matches!(
            event,
            Event::UserFriendlyNotice {
                server_id: Some(ServerId(2)),
                action: Some(SuggestedAction::UseAlternateNick(nick)),
                ..
            } if nick == "alice_"
        )
    })
    .expect("433 should emit a notice with UseAlternateNick(alice_)");

    match event {
        Event::UserFriendlyNotice { title, .. } => {
            assert!(title.contains("alice"), "unexpected title: {title}");
        }
        other => panic!("unexpected event: {other:?}"),
    }

    engine.shutdown();
    server.shutdown();
}

#[test]
fn engine_sasl_failure_emits_edit_credentials_and_does_not_reconnect() {
    let server = MockIrcServer::spawn_with(MockConfig {
        scenario: FaultScenario::SaslFail,
        ..MockConfig::default()
    })
    .expect("spawn mock server with SaslFail");

    let config = server_config(3, server.addr().port(), "alice").with_sasl("alice", "wrong");
    let engine = Engine::spawn(EngineConfig::default(), vec![config])
        .expect("engine coordinator should spawn");
    let mut pending = VecDeque::new();

    engine
        .try_send(Command::ConnectServer {
            server_id: ServerId(3),
        })
        .expect("enqueue ConnectServer");

    wait_for(&engine, &mut pending, Duration::from_secs(5), |event| {
        matches!(
            event,
            Event::UserFriendlyNotice {
                server_id: Some(ServerId(3)),
                action: Some(SuggestedAction::EditCredentials(ServerId(3))),
                ..
            }
        )
    })
    .expect("904 should emit a notice with EditCredentials");

    wait_for(&engine, &mut pending, Duration::from_secs(2), |event| {
        matches!(
            event,
            Event::ServerStateChanged {
                server_id: ServerId(3),
                state: ConnectionState::Disconnected {
                    reason: Some(DisconnectReason::SaslFailed),
                },
            }
        )
    })
    .expect("SASL failure should transition to Disconnected(SaslFailed)");

    let deadline = Instant::now() + Duration::from_millis(300);
    while let Some(remaining) = deadline.checked_duration_since(Instant::now()) {
        match next_event(&engine, &mut pending, remaining) {
            Some(Event::ServerStateChanged {
                state:
                    ConnectionState::Reconnecting { .. }
                    | ConnectionState::Connecting { .. }
                    | ConnectionState::Registered { .. },
                ..
            }) => panic!("SASL failure must not trigger automatic reconnect"),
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
        "only the initial connection should be made"
    );

    engine.shutdown();
    server.shutdown();
}

#[test]
fn engine_ignored_ping_times_out_and_schedules_reconnect() {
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
    let config = server_config(4, server.addr().port(), "alice");
    let engine =
        Engine::spawn(engine_config, vec![config]).expect("engine coordinator should spawn");
    let mut pending = VecDeque::new();

    engine
        .try_send(Command::ConnectServer {
            server_id: ServerId(4),
        })
        .expect("enqueue ConnectServer");

    wait_for(&engine, &mut pending, Duration::from_secs(5), |event| {
        matches!(
            event,
            Event::ServerStateChanged {
                server_id: ServerId(4),
                state: ConnectionState::Registered { .. },
            }
        )
    })
    .expect("engine should register before watchdog idle interval");

    let event = wait_for(&engine, &mut pending, Duration::from_secs(3), |event| {
        matches!(
            event,
            Event::ServerStateChanged {
                server_id: ServerId(4),
                state: ConnectionState::Reconnecting {
                    next_retry_ms,
                    last_error: DisconnectReason::PingTimeout,
                    ..
                },
            } if *next_retry_ms > 0
        )
    })
    .expect("watchdog timeout should emit Reconnecting(PingTimeout) with positive delay");
    match event {
        Event::ServerStateChanged {
            state:
                ConnectionState::Reconnecting {
                    attempt,
                    next_retry_ms,
                    ..
                },
            ..
        } => {
            assert!(attempt >= 1);
            assert!(next_retry_ms > 0);
        }
        other => panic!("unexpected event: {other:?}"),
    }

    engine.shutdown();
    server.shutdown();
}

#[test]
fn engine_drop_after_lines_reconnects_automatically() {
    let server = MockIrcServer::spawn_with(MockConfig {
        scenario: FaultScenario::DropAfterLines(5),
        ..MockConfig::default()
    })
    .expect("spawn mock server with DropAfterLines");

    let config = server_config(5, server.addr().port(), "alice");
    let engine = Engine::spawn(EngineConfig::default(), vec![config])
        .expect("engine coordinator should spawn");
    let mut pending = VecDeque::new();

    engine
        .try_send(Command::ConnectServer {
            server_id: ServerId(5),
        })
        .expect("enqueue ConnectServer");

    wait_for(&engine, &mut pending, Duration::from_secs(5), |event| {
        matches!(
            event,
            Event::ServerStateChanged {
                server_id: ServerId(5),
                state: ConnectionState::Reconnecting {
                    next_retry_ms,
                    ..
                },
            } if *next_retry_ms > 0
        )
    })
    .expect("abrupt server close should emit Reconnecting");

    wait_for(&engine, &mut pending, Duration::from_secs(6), |event| {
        matches!(
            event,
            Event::ServerStateChanged {
                server_id: ServerId(5),
                state: ConnectionState::Connecting { attempt, .. },
            } if *attempt >= 2
        )
    })
    .expect("engine should automatically attempt a second connection");

    assert!(
        wait_for_condition(Duration::from_secs(2), || {
            server
                .recorded_commands()
                .iter()
                .filter(|line| line.as_str() == "CAP LS 302")
                .count()
                >= 2
        }),
        "second connection should send CAP LS 302 again"
    );

    engine.shutdown();
    server.shutdown();
}

#[test]
fn engine_disconnect_sends_quit_and_shutdown_joins_threads() {
    let server = MockIrcServer::spawn().expect("spawn mock server");
    let config = server_config(6, server.addr().port(), "alice");
    let engine = Engine::spawn(EngineConfig::default(), vec![config])
        .expect("engine coordinator should spawn");
    let mut pending = VecDeque::new();

    engine
        .try_send(Command::ConnectServer {
            server_id: ServerId(6),
        })
        .expect("enqueue ConnectServer");

    wait_for(&engine, &mut pending, Duration::from_secs(5), |event| {
        matches!(
            event,
            Event::ServerStateChanged {
                server_id: ServerId(6),
                state: ConnectionState::Registered { .. },
            }
        )
    })
    .expect("engine should register");

    engine
        .try_send(Command::DisconnectServer {
            server_id: ServerId(6),
            reason: Some("bye now".to_owned()),
        })
        .expect("enqueue DisconnectServer");

    wait_for(&engine, &mut pending, Duration::from_secs(2), |event| {
        matches!(
            event,
            Event::ServerStateChanged {
                server_id: ServerId(6),
                state: ConnectionState::Disconnected {
                    reason: Some(DisconnectReason::UserRequested),
                },
            }
        )
    })
    .expect("DisconnectServer should emit Disconnected(UserRequested)");

    assert!(
        wait_for_condition(Duration::from_secs(1), || {
            server
                .recorded_commands()
                .iter()
                .any(|line| line == "QUIT :bye now")
        }),
        "DisconnectServer should send QUIT with the provided reason"
    );

    let started = Instant::now();
    engine.shutdown();
    let elapsed = started.elapsed();
    assert!(
        elapsed < Duration::from_secs(2),
        "shutdown should join coordinator and session threads promptly, took {elapsed:?}"
    );

    server.shutdown();
}

#[test]
fn engine_server_config_debug_redacts_sasl_password() {
    let config = server_config(7, 6697, "alice").with_sasl("alice", "super-secret-password");
    let debug = format!("{config:?}");
    assert!(debug.contains("[REDACTED]"));
    assert!(!debug.contains("super-secret-password"));
}

#[test]
fn engine_resync_ui_replays_live_server_channel_and_member_state() {
    let server = MockIrcServer::spawn_with(MockConfig {
        names_on_join: vec!["alice".to_owned(), "bob".to_owned()],
        ..MockConfig::default()
    })
    .expect("spawn mock server");
    let engine = Engine::spawn(
        EngineConfig::default(),
        vec![server_config(9, server.addr().port(), "alice")],
    )
    .expect("engine coordinator should spawn");
    let mut pending = VecDeque::new();

    engine
        .try_send(Command::ConnectServer {
            server_id: ServerId(9),
        })
        .expect("enqueue ConnectServer");
    wait_for(&engine, &mut pending, Duration::from_secs(5), |event| {
        matches!(
            event,
            Event::ServerStateChanged {
                server_id: ServerId(9),
                state: ConnectionState::Registered { .. },
            }
        )
    })
    .expect("engine should register");

    engine
        .try_send(Command::JoinChannel {
            server_id: ServerId(9),
            name: "#resync".to_owned(),
            key: None,
        })
        .expect("enqueue JoinChannel");
    wait_for(&engine, &mut pending, Duration::from_secs(5), |event| {
        matches!(
            event,
            Event::ChannelListUpdated { server_id: ServerId(9), channels }
                if channels.iter().any(|channel| channel.name == "#resync")
        )
    })
    .expect("join should publish the channel");

    engine
        .try_send(Command::ResyncUi)
        .expect("enqueue ResyncUi");

    let deadline = Instant::now() + Duration::from_secs(5);
    let mut replayed = false;
    while let Some(remaining) = deadline.checked_duration_since(Instant::now()) {
        let Ok(batch) = engine.events().recv_timeout(remaining) else {
            break;
        };
        let has_state = batch.events.iter().any(|event| {
            matches!(
                event,
                Event::ServerStateChanged {
                    server_id: ServerId(9),
                    state: ConnectionState::Registered { .. },
                }
            )
        });
        let has_channel = batch.events.iter().any(|event| {
            matches!(
                event,
                Event::ChannelListUpdated { server_id: ServerId(9), channels }
                    if channels.iter().any(|channel| channel.name == "#resync")
            )
        });
        let has_members = batch.events.iter().any(|event| {
            matches!(
                event,
                Event::MembersDelta {
                    server_id: ServerId(9),
                    added,
                    ..
                } if added.iter().any(|member| member.nick == "bob")
            )
        });
        if has_state && has_channel && has_members {
            replayed = true;
            break;
        }
    }
    assert!(
        replayed,
        "ResyncUi should replay connection, channel, and member state in one batch"
    );

    engine.shutdown();
    server.shutdown();
}

#[test]
fn engine_emits_network_status_with_measured_ping_rtt() {
    let server = MockIrcServer::spawn().expect("spawn mock server");
    let engine_config = EngineConfig {
        ping_idle_interval: Duration::from_millis(50),
        ping_timeout: Duration::from_millis(500),
        ..EngineConfig::default()
    };
    let config = server_config(8, server.addr().port(), "alice");
    let engine =
        Engine::spawn(engine_config, vec![config]).expect("engine coordinator should spawn");
    let mut pending = VecDeque::new();

    engine
        .try_send(Command::ConnectServer {
            server_id: ServerId(8),
        })
        .expect("enqueue ConnectServer");

    wait_for(&engine, &mut pending, Duration::from_secs(5), |event| {
        matches!(
            event,
            Event::ServerStateChanged {
                server_id: ServerId(8),
                state: ConnectionState::Registered { .. },
            }
        )
    })
    .expect("engine should register before watchdog idle interval");

    let status = wait_for(&engine, &mut pending, Duration::from_secs(3), |event| {
        matches!(
            event,
            Event::ServerNetworkStatus {
                server_id: ServerId(8),
                rtt_ms: Some(_),
                tls_enabled: false,
            }
        )
    })
    .expect("watchdog PING/PONG should publish measured RTT");

    match status {
        Event::ServerNetworkStatus { rtt_ms, .. } => {
            assert!(rtt_ms.is_some_and(|ms| ms < 5_000));
        }
        other => panic!("unexpected event: {other:?}"),
    }

    engine.shutdown();
    server.shutdown();
}
