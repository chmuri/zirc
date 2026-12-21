//! Deterministic offline tests for scoped scrollback search (TASK-07.02).
//!
//! All tests use loopback `127.0.0.1:0` servers only — zero internet access.

#![forbid(unsafe_code)]
#![allow(clippy::expect_used)]

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use irc_client::transport::TlsMode;
use irc_client::{Engine, EngineConfig, EngineServerConfig};
use irc_core::{ChannelId, Command, ConnectionState, Event, SearchHit, SearchScope, ServerId};
use irc_testkit::{FaultScenario, MockConfig, MockIrcServer};

const TIMEOUT: Duration = Duration::from_secs(10);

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

fn wait_registered_nick(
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

fn join_and_wait_history(
    engine: &Engine,
    pending: &mut VecDeque<Event>,
    server_id: ServerId,
    name: &str,
    expected_messages: usize,
) -> ChannelId {
    engine
        .try_send(Command::JoinChannel {
            server_id,
            name: name.to_owned(),
            key: None,
        })
        .expect("enqueue JoinChannel");
    let event = wait_for(engine, pending, TIMEOUT, |event| {
        matches!(
            event,
            Event::HistoryWindowLoaded { server_id: id, messages, .. }
                if *id == server_id && messages.len() == expected_messages
        )
    })
    .expect("HistoryWindowLoaded should arrive");
    match event {
        Event::HistoryWindowLoaded { channel_id, .. } => channel_id,
        other => panic!("unexpected event: {other:?}"),
    }
}

#[allow(clippy::too_many_arguments)]
fn search(
    engine: &Engine,
    pending: &mut VecDeque<Event>,
    request_id: u64,
    server_id: ServerId,
    channel_id: ChannelId,
    scope: SearchScope,
    query: &str,
    limit: usize,
) -> Vec<SearchHit> {
    engine
        .try_send(Command::SearchChannel {
            request_id,
            server_id,
            channel_id,
            scope,
            query: query.to_owned(),
            limit,
        })
        .expect("enqueue SearchChannel");
    let event = wait_for(
        engine,
        pending,
        TIMEOUT,
        |event| matches!(event, Event::SearchResults { request_id: id, .. } if *id == request_id),
    )
    .expect("SearchResults should arrive");
    match event {
        Event::SearchResults { hits, .. } => hits,
        other => panic!("unexpected event: {other:?}"),
    }
}

#[test]
fn channel_search_filters_from_and_reports_sender_context_offsets() {
    let server = MockIrcServer::spawn_with(MockConfig {
        caps: "multi-prefix message-tags server-time echo-message batch chathistory".to_owned(),
        post_join_lines: vec![
            ":alice!a@mock PRIVMSG #alpha :needle from alice".to_owned(),
            ":bob!b@mock PRIVMSG #alpha :needle from bob".to_owned(),
            ":alice!a@mock PRIVMSG #alpha :other line".to_owned(),
        ],
        ..MockConfig::default()
    })
    .expect("spawn mock server");
    let engine = Engine::spawn(
        EngineConfig::default(),
        vec![server_config(11, server.addr().port(), "me")],
    )
    .expect("spawn engine");
    let mut pending = VecDeque::new();
    wait_registered_nick(&engine, ServerId(11), "me", &mut pending);
    engine
        .try_send(Command::JoinChannel {
            server_id: ServerId(11),
            name: "#alpha".to_owned(),
            key: None,
        })
        .expect("enqueue JoinChannel");
    let last = wait_for(&engine, &mut pending, TIMEOUT, |event| {
        matches!(
            event,
            Event::MessagesAppended { messages, .. }
                if messages.iter().any(|m| m.spans.iter().any(|s| s.text == "other line"))
        )
    })
    .expect("post-join messages should arrive");
    let channel_id = match last {
        Event::MessagesAppended { channel_id, .. } => channel_id,
        other => panic!("unexpected event: {other:?}"),
    };

    let hits = search(
        &engine,
        &mut pending,
        1,
        ServerId(11),
        channel_id,
        SearchScope::Channel,
        "from:alice needle",
        10,
    );
    assert_eq!(hits.len(), 1);
    let hit = &hits[0];
    assert_eq!(hit.sender, "alice");
    assert_eq!(hit.server_id, Some(ServerId(11)));
    assert_eq!(hit.channel_id, Some(channel_id));
    assert_eq!(hit.channel_name.as_deref(), Some("#alpha"));
    assert!(hit.timestamp_ms > 0);
    assert_eq!(
        &hit.snippet[hit.snippet_match_start..hit.snippet_match_end],
        "needle"
    );

    let from_only = search(
        &engine,
        &mut pending,
        2,
        ServerId(11),
        channel_id,
        SearchScope::Channel,
        "from:bob",
        10,
    );
    assert_eq!(from_only.len(), 1);
    assert_eq!(from_only[0].sender, "bob");

    let empty = search(
        &engine,
        &mut pending,
        3,
        ServerId(11),
        channel_id,
        SearchScope::Channel,
        "   ",
        10,
    );
    assert!(empty.is_empty());

    engine.shutdown();
    server.shutdown();
}

#[test]
fn server_and_all_scopes_merge_buffers_with_limit_and_channel_names() {
    let make_server = |count: usize| {
        MockIrcServer::spawn_with(MockConfig {
            scenario: FaultScenario::BurstOnJoin {
                count,
                batched: true,
            },
            ..MockConfig::default()
        })
        .expect("spawn mock server")
    };
    let server_one = make_server(6);
    let server_two = make_server(6);
    let engine = Engine::spawn(
        EngineConfig::default(),
        vec![
            server_config(1, server_one.addr().port(), "alice"),
            server_config(2, server_two.addr().port(), "bob"),
        ],
    )
    .expect("spawn engine");
    let mut pending = VecDeque::new();
    wait_registered_nick(&engine, ServerId(1), "alice", &mut pending);
    wait_registered_nick(&engine, ServerId(2), "bob", &mut pending);

    let one_a = join_and_wait_history(&engine, &mut pending, ServerId(1), "#one-a", 6);
    let one_b = join_and_wait_history(&engine, &mut pending, ServerId(1), "#one-b", 6);
    let two_a = join_and_wait_history(&engine, &mut pending, ServerId(2), "#two-a", 6);

    let channel_hits = search(
        &engine,
        &mut pending,
        10,
        ServerId(1),
        one_a,
        SearchScope::Channel,
        "burst message #3",
        20,
    );
    assert_eq!(channel_hits.len(), 1);
    assert_eq!(channel_hits[0].channel_name.as_deref(), Some("#one-a"));

    let server_hits = search(
        &engine,
        &mut pending,
        11,
        ServerId(1),
        one_a,
        SearchScope::Server,
        "burst message #3",
        20,
    );
    assert_eq!(server_hits.len(), 2);
    let mut names: Vec<&str> = server_hits
        .iter()
        .filter_map(|hit| hit.channel_name.as_deref())
        .collect();
    names.sort_unstable();
    assert_eq!(names, vec!["#one-a", "#one-b"]);
    assert!(
        server_hits
            .iter()
            .all(|hit| hit.server_id == Some(ServerId(1)))
    );
    assert!(server_hits.iter().any(|hit| hit.channel_id == Some(one_b)));

    let all_hits = search(
        &engine,
        &mut pending,
        12,
        ServerId(1),
        one_a,
        SearchScope::All,
        "burst message #3",
        20,
    );
    assert_eq!(all_hits.len(), 3);
    assert!(all_hits.iter().any(|hit| hit.server_id == Some(ServerId(2))
        && hit.channel_id == Some(two_a)
        && hit.channel_name.as_deref() == Some("#two-a")));

    let limited = search(
        &engine,
        &mut pending,
        13,
        ServerId(1),
        one_a,
        SearchScope::All,
        "burst message",
        2,
    );
    assert_eq!(limited.len(), 2);

    let capped = search(
        &engine,
        &mut pending,
        14,
        ServerId(1),
        one_a,
        SearchScope::All,
        "burst message",
        500,
    );
    assert_eq!(capped.len(), 18);

    engine.shutdown();
    server_one.shutdown();
    server_two.shutdown();
}

#[test]
fn search_limit_is_clamped_to_100_and_empty_query_returns_no_hits() {
    let server = MockIrcServer::spawn_with(MockConfig {
        scenario: FaultScenario::BurstOnJoin {
            count: 130,
            batched: true,
        },
        ..MockConfig::default()
    })
    .expect("spawn mock server");
    let engine = Engine::spawn(
        EngineConfig::default(),
        vec![server_config(3, server.addr().port(), "alice")],
    )
    .expect("spawn engine");
    let mut pending = VecDeque::new();
    wait_registered_nick(&engine, ServerId(3), "alice", &mut pending);
    let channel_id = join_and_wait_history(&engine, &mut pending, ServerId(3), "#burst", 130);

    let hits = search(
        &engine,
        &mut pending,
        20,
        ServerId(3),
        channel_id,
        SearchScope::Channel,
        "burst message",
        10_000,
    );
    assert_eq!(hits.len(), 100);
    assert!(hits[0].timestamp_ms >= hits[1].timestamp_ms);
    assert!(hits[0].msg_id.0 > hits[1].msg_id.0);
    assert_eq!(hits[0].snippet, "burst message #129");

    let empty = search(
        &engine,
        &mut pending,
        21,
        ServerId(3),
        channel_id,
        SearchScope::Channel,
        "",
        10,
    );
    assert!(empty.is_empty());

    engine.shutdown();
    server.shutdown();
}
