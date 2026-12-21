//! Deterministic offline E2E tests for the `Ctrl+K` quick-switcher backend
//! (TASK-08.05): channels, DMs, networks, ranking kinds, and result limits.
//!
//! All tests use loopback `127.0.0.1:0` servers only — zero internet access.

#![forbid(unsafe_code)]
#![allow(clippy::expect_used)]

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use irc_client::transport::TlsMode;
use irc_client::{Engine, EngineConfig, EngineServerConfig};
use irc_core::{Command, ConnectionState, Event, QuickSwitchItem, QuickSwitchKind, ServerId};
use irc_testkit::{MockConfig, MockIrcServer};

const TIMEOUT: Duration = Duration::from_secs(6);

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

fn wait_for_channel_named(
    engine: &Engine,
    server_id: ServerId,
    name: &str,
    pending: &mut VecDeque<Event>,
) {
    wait_for(engine, pending, TIMEOUT, |event| {
        matches!(
            event,
            Event::ChannelListUpdated { server_id: id, channels }
                if *id == server_id && channels.iter().any(|channel| channel.name == name)
        )
    })
    .unwrap_or_else(|| panic!("timed out waiting for channel {name}"));
}

fn quick_switch(
    engine: &Engine,
    pending: &mut VecDeque<Event>,
    query: &str,
    limit: usize,
) -> Vec<QuickSwitchItem> {
    engine
        .try_send(Command::QuickSwitchQuery {
            query: query.to_owned(),
            limit,
        })
        .expect("enqueue QuickSwitchQuery");
    let event = wait_for(engine, pending, TIMEOUT, |event| {
        matches!(event, Event::QuickSwitchResults { .. })
    })
    .expect("QuickSwitchResults should arrive");
    match event {
        Event::QuickSwitchResults { items } => items,
        other => panic!("unexpected event: {other:?}"),
    }
}

#[test]
fn quick_switch_ranks_channels_dms_and_networks_with_limit() {
    let server = MockIrcServer::spawn_with(MockConfig::default()).expect("spawn mock server");
    let mut config = EngineServerConfig::new(
        ServerId(1),
        "127.0.0.1",
        server.addr().port(),
        TlsMode::PlainLoopback,
        "alice",
    );
    config.name = "TestNet".to_owned();
    let engine = Engine::spawn(EngineConfig::default(), vec![config]).expect("spawn engine");
    let mut pending = VecDeque::new();
    wait_registered(&engine, ServerId(1), "alice", &mut pending);

    for name in ["#alpha", "#beta"] {
        engine
            .try_send(Command::JoinChannel {
                server_id: ServerId(1),
                name: name.to_owned(),
                key: None,
            })
            .expect("enqueue JoinChannel");
        wait_for_channel_named(&engine, ServerId(1), name, &mut pending);
    }
    engine
        .try_send(Command::ExecuteSlashCommand {
            server_id: ServerId(1),
            channel_id: None,
            raw_input: "/query bob".to_owned(),
        })
        .expect("enqueue /query");
    wait_for_channel_named(&engine, ServerId(1), "bob", &mut pending);

    // Fuzzy channel query returns the channel kind with server context.
    let items = quick_switch(&engine, &mut pending, "alph", 20);
    let alpha = items
        .iter()
        .find(|item| item.label == "#alpha")
        .expect("#alpha should be ranked");
    assert_eq!(alpha.kind, QuickSwitchKind::Channel);
    assert_eq!(alpha.server_id, ServerId(1));
    assert_eq!(alpha.server_name, "TestNet");
    assert!(alpha.score > 0);

    // DM entries are classified separately.
    let items = quick_switch(&engine, &mut pending, "bob", 20);
    let dm = items
        .iter()
        .find(|item| item.label == "bob")
        .expect("DM buffer should be ranked");
    assert_eq!(dm.kind, QuickSwitchKind::DirectMessage);
    assert_eq!(dm.server_name, "TestNet");

    // Empty query returns recency-ordered top entries including the network.
    let items = quick_switch(&engine, &mut pending, "", 20);
    let network = items
        .iter()
        .find(|item| item.kind == QuickSwitchKind::Network)
        .expect("network entry should be present");
    assert_eq!(network.server_id, ServerId(1));
    assert_eq!(network.channel_id.0, 0);
    assert_eq!(network.label, "TestNet");
    assert!(
        items
            .iter()
            .any(|item| item.kind == QuickSwitchKind::Channel)
    );
    assert!(
        items
            .iter()
            .any(|item| item.kind == QuickSwitchKind::DirectMessage)
    );

    // Limit is honored (channels + DM + network = 4 candidates).
    let limited = quick_switch(&engine, &mut pending, "", 2);
    assert_eq!(limited.len(), 2);

    // Unmatched query yields no results (UI renders the empty hint).
    let empty = quick_switch(&engine, &mut pending, "zzzzzz-not-found", 20);
    assert!(empty.is_empty());

    engine.shutdown();
    server.shutdown();
}
