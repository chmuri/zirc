//! Offline integration tests for the Raw IRC Log diagnostics buffer (TASK-11.03).

#![forbid(unsafe_code)]
#![allow(clippy::expect_used)]

use std::collections::VecDeque;
use std::thread;
use std::time::{Duration, Instant};

use irc_client::transport::TlsMode;
use irc_client::{Engine, EngineConfig, EngineServerConfig};
use irc_core::{
    AdvancedPatch, ChannelId, Command, ConfigPatch, ConnectionState, Event, RawLogDirection,
    ServerId,
};
use irc_testkit::{MockConfig, MockIrcServer};

const TIMEOUT: Duration = Duration::from_secs(5);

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

fn wait_registered(engine: &Engine, server_id: ServerId, pending: &mut VecDeque<Event>) {
    engine
        .try_send(Command::ConnectServer { server_id })
        .expect("enqueue ConnectServer");
    wait_for(engine, pending, TIMEOUT, |event| {
        matches!(
            event,
            Event::ServerStateChanged {
                server_id: id,
                state: ConnectionState::Registered { .. },
            } if *id == server_id
        )
    })
    .expect("engine should register");
}

fn wait_channel_id(
    engine: &Engine,
    server_id: ServerId,
    name: &str,
    pending: &mut VecDeque<Event>,
) -> ChannelId {
    let deadline = Instant::now() + TIMEOUT;
    loop {
        let remaining = deadline
            .checked_duration_since(Instant::now())
            .expect("timed out waiting for channel list");
        match next_event(engine, pending, remaining) {
            Some(Event::ChannelListUpdated {
                server_id: id,
                channels,
            }) if id == server_id => {
                if let Some(channel) = channels.iter().find(|channel| channel.name == name) {
                    return channel.id;
                }
            }
            Some(_) => {}
            None => panic!("timed out waiting for channel {name}"),
        }
    }
}

fn join_channel(
    engine: &Engine,
    server_id: ServerId,
    name: &str,
    pending: &mut VecDeque<Event>,
) -> ChannelId {
    engine
        .try_send(Command::JoinChannel {
            server_id,
            name: name.to_owned(),
            key: None,
        })
        .expect("enqueue JoinChannel");
    wait_channel_id(engine, server_id, name, pending)
}

fn request_raw_log(
    engine: &Engine,
    pending: &mut VecDeque<Event>,
    request_id: u64,
    server_id: Option<ServerId>,
    direction: Option<RawLogDirection>,
    command: Option<&str>,
    limit: Option<usize>,
) -> Vec<irc_core::RawLogEntry> {
    engine
        .try_send(Command::RequestRawLog {
            request_id,
            server_id,
            direction,
            command: command.map(str::to_owned),
            limit,
        })
        .expect("enqueue RequestRawLog");
    wait_for(engine, pending, TIMEOUT, |event| {
        matches!(
            event,
            Event::RawLogLines {
                request_id: id,
                ..
            } if *id == request_id
        )
    })
    .map(|event| match event {
        Event::RawLogLines { entries, .. } => entries,
        _ => unreachable!(),
    })
    .expect("raw_log_lines response")
}

#[test]
fn raw_log_is_disabled_by_default_and_updates_config_enables_live() {
    let server = MockIrcServer::spawn().expect("spawn mock server");
    let engine = Engine::spawn(
        EngineConfig::default(),
        vec![server_config(1, server.addr().port(), "alice")],
    )
    .expect("spawn engine");
    let mut pending = VecDeque::new();
    wait_registered(&engine, ServerId(1), &mut pending);
    let channel_id = join_channel(&engine, ServerId(1), "#test", &mut pending);
    engine
        .try_send(Command::SendMessage {
            server_id: ServerId(1),
            channel_id,
            text: "before-enable".to_owned(),
            reply_to: None,
        })
        .expect("send message");

    let entries = request_raw_log(&engine, &mut pending, 1, None, None, None, None);
    assert!(entries.is_empty(), "raw_log must be off by default");

    engine
        .try_send(Command::UpdateConfig {
            patch: Box::new(ConfigPatch {
                advanced: Some(AdvancedPatch {
                    raw_log: Some(true),
                    log_level: None,
                }),
                ..ConfigPatch::default()
            }),
        })
        .expect("enable raw log");
    wait_for(&engine, &mut pending, TIMEOUT, |event| {
        matches!(event, Event::ConfigUpdated { .. })
    })
    .expect("config updated");

    engine
        .try_send(Command::SendMessage {
            server_id: ServerId(1),
            channel_id,
            text: "while-enabled".to_owned(),
            reply_to: None,
        })
        .expect("send message");
    engine
        .try_send(Command::JoinChannel {
            server_id: ServerId(1),
            name: "#live".to_owned(),
            key: None,
        })
        .expect("join channel");
    let deadline = Instant::now() + TIMEOUT;
    let entries = loop {
        let entries = request_raw_log(&engine, &mut pending, 2, None, None, None, None);
        if entries.iter().any(|entry| {
            entry.direction == RawLogDirection::Out && entry.line.starts_with("PRIVMSG ")
        }) && entries
            .iter()
            .any(|entry| entry.direction == RawLogDirection::Out && entry.line.starts_with("JOIN "))
        {
            break entries;
        }
        assert!(Instant::now() < deadline, "timed out waiting for raw lines");
        thread::sleep(Duration::from_millis(20));
    };
    assert!(entries.iter().all(|entry| entry.server_id == ServerId(1)));
    assert!(entries.iter().all(|entry| entry.timestamp_ms > 0));

    let filtered = request_raw_log(
        &engine,
        &mut pending,
        3,
        Some(ServerId(1)),
        Some(RawLogDirection::Out),
        Some("PRIV"),
        Some(100),
    );
    assert!(!filtered.is_empty());
    assert!(
        filtered
            .iter()
            .all(|entry| entry.direction == RawLogDirection::Out
                && entry.line.starts_with("PRIVMSG "))
    );
    assert!(
        filtered
            .iter()
            .all(|entry| !entry.line.contains("before-enable"))
    );

    let wrong_server = request_raw_log(
        &engine,
        &mut pending,
        4,
        Some(ServerId(99)),
        None,
        None,
        None,
    );
    assert!(wrong_server.is_empty());

    engine
        .try_send(Command::UpdateConfig {
            patch: Box::new(ConfigPatch {
                advanced: Some(AdvancedPatch {
                    raw_log: Some(false),
                    log_level: None,
                }),
                ..ConfigPatch::default()
            }),
        })
        .expect("disable raw log");
    wait_for(
        &engine,
        &mut pending,
        TIMEOUT,
        |event| matches!(event, Event::ConfigUpdated { revision } if *revision >= 2),
    )
    .expect("config updated");

    let after_disable = request_raw_log(&engine, &mut pending, 5, None, None, None, None);
    assert!(
        after_disable.is_empty(),
        "disabling raw log stops capture and clears the buffer"
    );

    engine
        .try_send(Command::SendMessage {
            server_id: ServerId(1),
            channel_id,
            text: "after-disable".to_owned(),
            reply_to: None,
        })
        .expect("send message");
    thread::sleep(Duration::from_millis(80));
    let still_empty = request_raw_log(&engine, &mut pending, 6, None, None, None, None);
    assert!(still_empty.is_empty());

    engine.shutdown();
    server.shutdown();
}

#[test]
fn raw_log_masks_secrets_and_escapes_controls_and_incoming_lines() {
    let server = MockIrcServer::spawn_with(MockConfig {
        post_join_lines: vec![
            ":alice!u@mock PRIVMSG #test :hello from server".to_owned(),
            ":alice!u@mock PRIVMSG #test :bell\u{0007}null\u{0000}line".to_owned(),
        ],
        ..MockConfig::default()
    })
    .expect("spawn mock server");
    let mut cfg = server_config(7, server.addr().port(), "alice");
    cfg.server_password = Some("server-secret-password".to_owned());
    cfg.sasl_mechanism = Some("PLAIN".to_owned());
    cfg.sasl_username = Some("alice".to_owned());
    cfg.sasl_password = Some("sasl-secret-password".to_owned());
    let engine = Engine::spawn(
        EngineConfig {
            raw_log: true,
            ..EngineConfig::default()
        },
        vec![cfg],
    )
    .expect("spawn engine");
    let mut pending = VecDeque::new();
    wait_registered(&engine, ServerId(7), &mut pending);
    let channel_id = join_channel(&engine, ServerId(7), "#test", &mut pending);

    let deadline = Instant::now() + TIMEOUT;
    let entries = loop {
        let entries = request_raw_log(&engine, &mut pending, 10, None, None, None, None);
        let has_in = entries.iter().any(|entry| {
            entry.direction == RawLogDirection::In && entry.line.contains("hello from server")
        });
        let has_join = entries.iter().any(|entry| {
            entry.direction == RawLogDirection::Out && entry.line.starts_with("JOIN ")
        });
        if has_in && has_join {
            break entries;
        }
        assert!(Instant::now() < deadline, "timed out waiting for raw lines");
        thread::sleep(Duration::from_millis(20));
    };

    let pass_line = entries
        .iter()
        .find(|entry| entry.direction == RawLogDirection::Out && entry.line.starts_with("PASS"))
        .expect("PASS line captured");
    assert_eq!(pass_line.line, "PASS [REDACTED]");
    let auth_line = entries
        .iter()
        .find(|entry| {
            entry.direction == RawLogDirection::Out && entry.line.starts_with("AUTHENTICATE")
        })
        .expect("AUTHENTICATE line captured");
    assert_eq!(auth_line.line, "AUTHENTICATE [REDACTED]");
    for entry in &entries {
        assert!(!entry.line.contains("server-secret-password"));
        assert!(!entry.line.contains("sasl-secret-password"));
        assert!(!entry.line.contains("server-secret"));
    }
    let control = entries
        .iter()
        .find(|entry| entry.line.contains("bell"))
        .expect("control-char line captured");
    assert!(
        control.line.contains("\\x07"),
        "BEL must be escaped: {:?}",
        control.line
    );
    assert!(
        control.line.contains("\\x00"),
        "NUL must be escaped: {:?}",
        control.line
    );
    assert!(!control.line.chars().any(char::is_control));

    engine
        .try_send(Command::SendMessage {
            server_id: ServerId(7),
            channel_id,
            text: "outbound-msg".to_owned(),
            reply_to: None,
        })
        .expect("send message");
    let deadline = Instant::now() + TIMEOUT;
    loop {
        let entries = request_raw_log(
            &engine,
            &mut pending,
            11,
            Some(ServerId(7)),
            Some(RawLogDirection::Out),
            Some("PRIVMSG"),
            None,
        );
        if entries
            .iter()
            .any(|entry| entry.line.contains("PRIVMSG #test :outbound-msg"))
        {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for outbound PRIVMSG"
        );
        thread::sleep(Duration::from_millis(20));
    }

    engine.shutdown();
    server.shutdown();
}

#[test]
fn raw_log_is_bounded_to_1000_entries_and_truncates_long_lines() {
    let long_line = format!(":bot!u@mock PRIVMSG #test :{}", "ą".repeat(900));
    let mut post_lines = Vec::new();
    for i in 0..5 {
        post_lines.push(format!(":bot!u@mock PRIVMSG #test :extra-{i}"));
    }
    post_lines.push(long_line.clone());
    let server = MockIrcServer::spawn_with(MockConfig {
        scenario: irc_testkit::FaultScenario::BurstOnJoin {
            count: 1200,
            batched: false,
        },
        post_join_lines: post_lines,
        ..MockConfig::default()
    })
    .expect("spawn mock server");
    let engine = Engine::spawn(
        EngineConfig {
            raw_log: true,
            ..EngineConfig::default()
        },
        vec![server_config(3, server.addr().port(), "alice")],
    )
    .expect("spawn engine");
    let mut pending = VecDeque::new();
    wait_registered(&engine, ServerId(3), &mut pending);
    let _channel_id = join_channel(&engine, ServerId(3), "#test", &mut pending);

    let deadline = Instant::now() + TIMEOUT;
    let entries = loop {
        let entries = request_raw_log(
            &engine,
            &mut pending,
            20,
            Some(ServerId(3)),
            Some(RawLogDirection::In),
            Some("PRIVMSG"),
            None,
        );
        if entries.len() >= 1000 && entries.iter().any(|entry| entry.line.ends_with('…')) {
            break entries;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for flood buffer"
        );
        thread::sleep(Duration::from_millis(20));
    };
    assert_eq!(entries.len(), 1000, "ring buffer must stay bounded to 1000");

    let limited = request_raw_log(
        &engine,
        &mut pending,
        21,
        Some(ServerId(3)),
        None,
        Some("PRIVMSG"),
        Some(5),
    );
    assert_eq!(limited.len(), 5);
    assert!(limited.iter().all(|entry| entry.line.starts_with(":bot!")));

    // The oversized UTF-8 line is truncated on a valid character boundary with
    // an ellipsis marker; every retained line stays within the byte cap.
    assert!(long_line.len() > 1024);
    assert!(entries.iter().all(|entry| entry.line.len() <= 1024 + 3));
    let truncated = entries
        .iter()
        .find(|entry| entry.line.starts_with(":bot!u@mock PRIVMSG #test :ą"))
        .expect("long line captured");
    assert!(
        truncated.line.ends_with('…'),
        "long line must end with ellipsis"
    );
    assert!(truncated.line.len() <= 1024 + 3);

    engine.shutdown();
    server.shutdown();
}
