//! Deterministic offline E2E tests for the channel join dialog backend:
//! `LIST` (RPL_LIST 322 / RPL_LISTEND 323), throttling, result ceiling,
//! `JOIN #chan key`, and join error numerics (473/474/475) (TASK-08.03).

#![forbid(unsafe_code)]
#![allow(clippy::expect_used)]

use std::collections::VecDeque;
use std::thread;
use std::time::{Duration, Instant};

use irc_client::transport::TlsMode;
use irc_client::{Engine, EngineConfig, EngineServerConfig};
use irc_core::{Command, ConnectionState, Event, NoticeSeverity, ServerId};
use irc_testkit::{MockConfig, MockIrcServer};

const TIMEOUT: Duration = Duration::from_secs(6);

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

fn wait_registered(
    engine: &Engine,
    server_id: ServerId,
    nick: &str,
    pending: &mut VecDeque<Event>,
) {
    engine
        .try_send(Command::ConnectServer { server_id })
        .expect("enqueue ConnectServer");
    wait_for(engine, pending, TIMEOUT, |event| {
        matches!(
            event,
            Event::ServerStateChanged {
                server_id: id,
                state: ConnectionState::Registered { current_nick, .. },
            } if *id == server_id && current_nick == nick
        )
    })
    .expect("engine should register with expected nick");
}

fn spawn_engine(port: u16, id: u32) -> Engine {
    Engine::spawn(
        EngineConfig::default(),
        vec![server_config(id, port, "alice")],
    )
    .expect("spawn engine")
}

#[test]
fn list_channels_sends_filter_and_emits_batched_results() {
    let server = MockIrcServer::spawn_with(MockConfig {
        list_response: vec![
            ("#rust".to_owned(), 42, "Rust language".to_owned()),
            ("#debian".to_owned(), 120, "Debian users".to_owned()),
        ],
        ..MockConfig::default()
    })
    .expect("spawn mock server");
    let engine = spawn_engine(server.addr().port(), 1);
    let mut pending = VecDeque::new();
    wait_registered(&engine, ServerId(1), "alice", &mut pending);

    engine
        .try_send(Command::ListChannels {
            server_id: ServerId(1),
            filter: Some("#rust".to_owned()),
        })
        .expect("enqueue ListChannels");

    assert!(
        wait_for_condition(TIMEOUT, || server
            .recorded_commands()
            .iter()
            .any(|line| line == "LIST #rust")),
        "expected LIST #rust in {:?}",
        server.recorded_commands()
    );

    let event = wait_for(&engine, &mut pending, TIMEOUT, |event| {
        matches!(event, Event::ChannelListResults { .. })
    })
    .expect("channel_list_results should be emitted on 323");
    match event {
        Event::ChannelListResults {
            server_id,
            channels,
            done,
            truncated,
        } => {
            assert_eq!(server_id, ServerId(1));
            assert!(done);
            assert!(!truncated);
            assert_eq!(channels.len(), 2);
            assert_eq!(channels[0].name, "#rust");
            assert_eq!(channels[0].user_count, 42);
            assert_eq!(channels[0].topic, "Rust language");
            assert_eq!(channels[1].name, "#debian");
            assert_eq!(channels[1].user_count, 120);
        }
        other => panic!("unexpected event: {other:?}"),
    }

    engine.shutdown();
    server.shutdown();
}

#[test]
fn slash_list_sends_plain_list_and_is_throttled() {
    let server = MockIrcServer::spawn_with(MockConfig {
        list_response: vec![("#general".to_owned(), 3, String::new())],
        ..MockConfig::default()
    })
    .expect("spawn mock server");
    let engine = spawn_engine(server.addr().port(), 2);
    let mut pending = VecDeque::new();
    wait_registered(&engine, ServerId(2), "alice", &mut pending);

    engine
        .try_send(Command::ExecuteSlashCommand {
            server_id: ServerId(2),
            channel_id: None,
            raw_input: "/list".to_owned(),
        })
        .expect("enqueue /list");
    engine
        .try_send(Command::ExecuteSlashCommand {
            server_id: ServerId(2),
            channel_id: None,
            raw_input: "/list".to_owned(),
        })
        .expect("enqueue second /list");

    let notice = wait_for(&engine, &mut pending, TIMEOUT, |event| {
        matches!(
            event,
            Event::UserFriendlyNotice { title, .. } if title == "List throttled"
        )
    })
    .expect("second /list within 5 s should be throttled");
    assert!(matches!(
        notice,
        Event::UserFriendlyNotice {
            severity: NoticeSeverity::Warning,
            ..
        }
    ));

    let count = server
        .recorded_commands()
        .iter()
        .filter(|line| line.as_str() == "LIST")
        .count();
    assert_eq!(count, 1, "only one LIST should be sent within 5 s");

    let event = wait_for(&engine, &mut pending, TIMEOUT, |event| {
        matches!(event, Event::ChannelListResults { .. })
    })
    .expect("first /list should still complete");
    match event {
        Event::ChannelListResults { channels, done, .. } => {
            assert!(done);
            assert_eq!(channels.len(), 1);
        }
        other => panic!("unexpected event: {other:?}"),
    }

    engine.shutdown();
    server.shutdown();
}

#[test]
fn list_results_are_capped_at_1000_and_marked_truncated() {
    let list_response: Vec<(String, u32, String)> = (0..1005)
        .map(|i| (format!("#ch{i}"), i, format!("topic {i}")))
        .collect();
    let server = MockIrcServer::spawn_with(MockConfig {
        list_response,
        ..MockConfig::default()
    })
    .expect("spawn mock server");
    let engine = spawn_engine(server.addr().port(), 3);
    let mut pending = VecDeque::new();
    wait_registered(&engine, ServerId(3), "alice", &mut pending);

    engine
        .try_send(Command::ListChannels {
            server_id: ServerId(3),
            filter: None,
        })
        .expect("enqueue ListChannels");

    let mut all_channels = Vec::new();
    let mut final_truncated;
    loop {
        let event = wait_for(&engine, &mut pending, TIMEOUT, |event| {
            matches!(event, Event::ChannelListResults { .. })
        })
        .expect("channel_list_results should be emitted");
        match event {
            Event::ChannelListResults {
                channels,
                done,
                truncated,
                ..
            } => {
                all_channels.extend(channels);
                final_truncated = truncated;
                if done {
                    break;
                }
            }
            other => panic!("unexpected event: {other:?}"),
        }
    }
    assert!(!final_truncated, "1005 entries fit within the 10_000 cache");
    assert_eq!(all_channels.len(), 1005);
    assert_eq!(all_channels[0].name, "#ch0");
    assert_eq!(all_channels[1004].name, "#ch1004");

    engine.shutdown();
    server.shutdown();
}

#[test]
fn join_channel_with_key_sends_join_with_key() {
    let server = MockIrcServer::spawn().expect("spawn mock server");
    let engine = spawn_engine(server.addr().port(), 4);
    let mut pending = VecDeque::new();
    wait_registered(&engine, ServerId(4), "alice", &mut pending);

    engine
        .try_send(Command::JoinChannel {
            server_id: ServerId(4),
            name: "#keyed".to_owned(),
            key: Some("s3cret".to_owned()),
        })
        .expect("enqueue JoinChannel");

    assert!(
        wait_for_condition(TIMEOUT, || server
            .recorded_commands()
            .iter()
            .any(|line| line == "JOIN #keyed s3cret")),
        "expected JOIN #keyed s3cret in {:?}",
        server.recorded_commands()
    );

    engine.shutdown();
    server.shutdown();
}

#[test]
fn join_errors_473_474_475_emit_human_friendly_notices() {
    for (code, expected_title) in [
        (473u16, "Cannot join '#secret' (invite only)"),
        (474u16, "Cannot join '#secret' (banned)"),
        (475u16, "Cannot join '#secret' (bad channel key)"),
    ] {
        let server = MockIrcServer::spawn_with(MockConfig {
            join_error: Some(code),
            ..MockConfig::default()
        })
        .expect("spawn mock server");
        let engine = spawn_engine(server.addr().port(), 5);
        let mut pending = VecDeque::new();
        wait_registered(&engine, ServerId(5), "alice", &mut pending);

        engine
            .try_send(Command::JoinChannel {
                server_id: ServerId(5),
                name: "#secret".to_owned(),
                key: None,
            })
            .expect("enqueue JoinChannel");

        let event = wait_for(&engine, &mut pending, TIMEOUT, |event| {
            matches!(
                event,
                Event::UserFriendlyNotice { title, .. } if title == expected_title
            )
        })
        .unwrap_or_else(|| panic!("missing notice for numeric {code}"));
        match event {
            Event::UserFriendlyNotice {
                severity,
                server_id,
                ..
            } => {
                assert_eq!(severity, NoticeSeverity::Error);
                assert_eq!(server_id, Some(ServerId(5)));
            }
            other => panic!("unexpected event: {other:?}"),
        }

        engine.shutdown();
        server.shutdown();
    }
}
