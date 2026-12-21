//! Deterministic offline tests for channel topic, mode flags, and member count
//! payloads in `ChannelListUpdated` (TASK-05.01).

#![forbid(unsafe_code)]
#![allow(clippy::expect_used)]

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use irc_client::transport::TlsMode;
use irc_client::{Engine, EngineConfig, EngineServerConfig};
use irc_core::{ChannelId, Command, ConnectionState, Event, ServerId};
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

#[test]
fn topic_numeric_mode_and_member_count_reach_channel_summary() {
    let server = MockIrcServer::spawn_with(MockConfig {
        names_on_join: vec!["@op".to_owned(), "alice".to_owned(), "+voice".to_owned()],
        post_join_lines: vec![
            ":mock.zirc.local 332 alice #topic :Numeric \u{0002}topic\u{000f} body".to_owned(),
            ":mock.zirc.local 333 alice #topic setter 1700000000".to_owned(),
            ":op!u@mock MODE #topic +mti".to_owned(),
        ],
        ..MockConfig::default()
    })
    .expect("spawn mock server");
    let engine = Engine::spawn(
        EngineConfig::default(),
        vec![server_config(11, server.addr().port(), "alice")],
    )
    .expect("spawn engine");
    let mut pending = VecDeque::new();
    wait_registered_nick(&engine, ServerId(11), "alice", &mut pending);

    engine
        .try_send(Command::JoinChannel {
            server_id: ServerId(11),
            name: "#topic".to_owned(),
            key: None,
        })
        .expect("join #topic");

    let topic = wait_for(&engine, &mut pending, TIMEOUT, |event| {
        matches!(event, Event::TopicChanged { set_by, .. } if set_by.as_deref() == Some("setter"))
    })
    .expect("332/333 should emit TopicChanged with setter");
    match topic {
        Event::TopicChanged { topic_spans, .. } => {
            let text: String = topic_spans.iter().map(|span| span.text.as_str()).collect();
            assert_eq!(text, "Numeric topic body");
            assert!(
                topic_spans
                    .iter()
                    .any(|span| span.style.bold && span.text == "topic")
            );
        }
        other => panic!("unexpected event: {other:?}"),
    }

    let summary = wait_for(&engine, &mut pending, TIMEOUT, |event| {
        matches!(
            event,
            Event::ChannelListUpdated { server_id, channels }
                if *server_id == ServerId(11)
                    && channels.iter().any(|channel| {
                        channel.name == "#topic"
                            && channel.member_count == 3
                            && channel.modes.contains('m')
                            && channel.modes.contains('t')
                            && channel.modes.contains('i')
                    })
        )
    })
    .expect("ChannelListUpdated should expose member_count and modes");
    match summary {
        Event::ChannelListUpdated { channels, .. } => {
            let channel = channels
                .into_iter()
                .find(|channel| channel.name == "#topic")
                .expect("channel summary present");
            assert_eq!(channel.member_count, 3);
            assert_eq!(channel.modes, "imt");
            assert_ne!(channel.id, ChannelId(0));
        }
        other => panic!("unexpected event: {other:?}"),
    }

    engine.shutdown();
    server.shutdown();
}

#[test]
fn topic_text_command_emits_formatted_topic_changed() {
    let server = MockIrcServer::spawn_with(MockConfig {
        post_join_lines: vec![
            ":op!u@mock TOPIC #live :Welcome \u{0002}bold\u{000f} topic".to_owned(),
        ],
        ..MockConfig::default()
    })
    .expect("spawn mock server");
    let engine = Engine::spawn(
        EngineConfig::default(),
        vec![server_config(12, server.addr().port(), "alice")],
    )
    .expect("spawn engine");
    let mut pending = VecDeque::new();
    wait_registered_nick(&engine, ServerId(12), "alice", &mut pending);

    engine
        .try_send(Command::JoinChannel {
            server_id: ServerId(12),
            name: "#live".to_owned(),
            key: None,
        })
        .expect("join #live");

    let topic = wait_for(&engine, &mut pending, TIMEOUT, |event| {
        matches!(event, Event::TopicChanged { .. })
    })
    .expect("TOPIC should emit TopicChanged");
    match topic {
        Event::TopicChanged {
            topic_spans,
            set_by,
            ..
        } => {
            assert_eq!(set_by.as_deref(), Some("op"));
            let text: String = topic_spans.iter().map(|span| span.text.as_str()).collect();
            assert_eq!(text, "Welcome bold topic");
            assert!(
                topic_spans
                    .iter()
                    .any(|span| span.style.bold && span.text == "bold")
            );
        }
        other => panic!("unexpected event: {other:?}"),
    }

    engine.shutdown();
    server.shutdown();
}
