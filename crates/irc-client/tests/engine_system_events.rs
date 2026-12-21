//! Deterministic offline tests for channel system events (TASK-05.03).
//!
//! Covers join/part/quit/nick/mode/topic/kick payloads, own-kick notices, and
//! that system entries do not break chat coalescing. Loopback only.

#![forbid(unsafe_code)]
#![allow(clippy::expect_used)]

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use irc_client::transport::TlsMode;
use irc_client::{Engine, EngineConfig, EngineServerConfig};
use irc_core::coalesce::MessageKind;
use irc_core::{
    ChannelId, ChatMessageView, Command, ConnectionState, Event, NoticeSeverity, ServerId,
    SystemEventKind,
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

fn message_text(message: &ChatMessageView) -> String {
    message
        .spans
        .iter()
        .map(|span| span.text.as_str())
        .collect::<Vec<_>>()
        .join("")
}

fn wait_for_channel_named(
    engine: &Engine,
    server_id: ServerId,
    name: &str,
    pending: &mut VecDeque<Event>,
) -> ChannelId {
    let event = wait_for(engine, pending, TIMEOUT, |event| {
        matches!(
            event,
            Event::ChannelListUpdated { server_id: id, channels }
                if *id == server_id && channels.iter().any(|channel| channel.name == name)
        )
    })
    .expect("ChannelListUpdated should include the joined channel");
    match event {
        Event::ChannelListUpdated { channels, .. } => channels
            .into_iter()
            .find(|channel| channel.name == name)
            .map(|channel| channel.id)
            .expect("channel id present"),
        other => panic!("unexpected event: {other:?}"),
    }
}

#[test]
fn emits_typed_system_events_with_detail_and_zero_unread_deltas() {
    let post_join_lines = vec![
        ":bob!b@mock JOIN #events".to_owned(),
        ":bob!b@mock PART #events :bye".to_owned(),
        ":carol!c@mock JOIN #events".to_owned(),
        ":carol!c@mock NICK carol2".to_owned(),
        ":op!o@mock MODE #events +o carol2".to_owned(),
        ":op!o@mock TOPIC #events :New topic".to_owned(),
        ":op!o@mock KICK #events carol2 :spam reason".to_owned(),
        ":dave!d@mock JOIN #events".to_owned(),
        ":dave!d@mock QUIT :*.net *.split".to_owned(),
    ];
    let server = MockIrcServer::spawn_with(MockConfig {
        post_join_lines,
        ..MockConfig::default()
    })
    .expect("spawn mock server");
    let engine = Engine::spawn(
        EngineConfig::default(),
        vec![server_config(21, server.addr().port(), "alice")],
    )
    .expect("spawn engine");
    let mut pending = VecDeque::new();
    wait_registered_nick(&engine, ServerId(21), "alice", &mut pending);
    engine
        .try_send(Command::JoinChannel {
            server_id: ServerId(21),
            name: "#events".to_owned(),
            key: None,
        })
        .expect("join #events");
    let channel_id = wait_for_channel_named(&engine, ServerId(21), "#events", &mut pending);

    let mut collected: Vec<ChatMessageView> = Vec::new();
    let deadline = Instant::now() + TIMEOUT;
    while collected.len() < 9 {
        let remaining = deadline
            .checked_duration_since(Instant::now())
            .expect("system events should arrive");
        match next_event(&engine, &mut pending, remaining) {
            Some(Event::MessagesAppended {
                channel_id: id,
                messages,
                unread_delta,
                mention_delta,
                ..
            }) if id == channel_id => {
                assert_eq!(unread_delta, 0);
                assert_eq!(mention_delta, 0);
                collected.extend(messages);
            }
            Some(_) => {}
            None => panic!("timed out waiting for system events: {collected:?}"),
        }
    }

    assert!(collected.iter().all(|message| {
        message.kind == MessageKind::System
            && message.system_event.is_some()
            && message.avatar_data_uri.is_none()
            && message.nick_color_hex.is_none()
            && message.sender_prefix.is_none()
            && !message.coalesced
    }));

    let find = |event: SystemEventKind, text: &str| {
        collected
            .iter()
            .find(|message| {
                message.system_event == Some(event) && message_text(message).contains(text)
            })
            .unwrap_or_else(|| panic!("missing {event:?} event containing {text:?}"))
    };

    let bob_join = find(SystemEventKind::Join, "bob joined the channel");
    assert_eq!(bob_join.sender, "bob");
    let bob_part = find(SystemEventKind::Part, "bob left the channel (bye)");
    assert_eq!(bob_part.system_detail.as_deref(), Some("bye"));
    let carol_join = find(SystemEventKind::Join, "carol joined the channel");
    assert_eq!(carol_join.sender, "carol");
    let nick = find(SystemEventKind::Nick, "carol changed nickname to carol2");
    assert_eq!(nick.system_detail.as_deref(), Some("carol2"));
    let mode = find(SystemEventKind::Mode, "op set mode +o carol2");
    assert_eq!(mode.system_detail.as_deref(), Some("+o carol2"));
    let topic = find(SystemEventKind::Topic, "op changed the topic to: New topic");
    assert_eq!(topic.system_detail.as_deref(), Some("New topic"));
    let kick = find(
        SystemEventKind::Kick,
        "op kicked carol2 from #events (spam reason)",
    );
    assert_eq!(kick.system_detail.as_deref(), Some("spam reason"));
    let quit = find(SystemEventKind::Quit, "dave quit (*.net *.split)");
    assert_eq!(quit.system_detail.as_deref(), Some("*.net *.split"));

    engine.shutdown();
    server.shutdown();
}

#[test]
fn own_kick_emits_error_user_friendly_notice() {
    let server = MockIrcServer::spawn_with(MockConfig {
        post_join_lines: vec![":op!o@mock KICK #events alice :bye reason".to_owned()],
        ..MockConfig::default()
    })
    .expect("spawn mock server");
    let engine = Engine::spawn(
        EngineConfig::default(),
        vec![server_config(22, server.addr().port(), "alice")],
    )
    .expect("spawn engine");
    let mut pending = VecDeque::new();
    wait_registered_nick(&engine, ServerId(22), "alice", &mut pending);
    engine
        .try_send(Command::JoinChannel {
            server_id: ServerId(22),
            name: "#events".to_owned(),
            key: None,
        })
        .expect("join #events");

    let notice = wait_for(&engine, &mut pending, TIMEOUT, |event| {
        matches!(event, Event::UserFriendlyNotice { .. })
    })
    .expect("own kick should emit a user-friendly notice");
    match notice {
        Event::UserFriendlyNotice {
            server_id,
            severity,
            title,
            body,
            ..
        } => {
            assert_eq!(server_id, Some(ServerId(22)));
            assert_eq!(severity, NoticeSeverity::Error);
            assert_eq!(title, "Kicked from channel");
            assert!(body.contains("#events"), "body should name channel: {body}");
            assert!(
                body.contains("bye reason"),
                "body should include reason: {body}"
            );
        }
        other => panic!("unexpected event: {other:?}"),
    }

    engine.shutdown();
    server.shutdown();
}

#[test]
fn system_event_between_chat_messages_does_not_break_coalescing() {
    let server = MockIrcServer::spawn_with(MockConfig {
        post_join_lines: vec![
            ":bob!b@mock JOIN #events".to_owned(),
            ":bob!b@mock PRIVMSG #events :first".to_owned(),
            ":carol!c@mock JOIN #events".to_owned(),
            ":bob!b@mock PRIVMSG #events :second".to_owned(),
        ],
        ..MockConfig::default()
    })
    .expect("spawn mock server");
    let engine = Engine::spawn(
        EngineConfig::default(),
        vec![server_config(23, server.addr().port(), "alice")],
    )
    .expect("spawn engine");
    let mut pending = VecDeque::new();
    wait_registered_nick(&engine, ServerId(23), "alice", &mut pending);
    engine
        .try_send(Command::JoinChannel {
            server_id: ServerId(23),
            name: "#events".to_owned(),
            key: None,
        })
        .expect("join #events");
    let channel_id = wait_for_channel_named(&engine, ServerId(23), "#events", &mut pending);

    let mut chat_messages: Vec<ChatMessageView> = Vec::new();
    let deadline = Instant::now() + TIMEOUT;
    while chat_messages.len() < 2 {
        let remaining = deadline
            .checked_duration_since(Instant::now())
            .expect("chat messages should arrive");
        match next_event(&engine, &mut pending, remaining) {
            Some(Event::MessagesAppended {
                channel_id: id,
                messages,
                ..
            }) if id == channel_id => {
                for message in messages {
                    if message.kind == MessageKind::Chat {
                        chat_messages.push(message);
                    }
                }
            }
            Some(_) => {}
            None => panic!("timed out waiting for chat messages: {chat_messages:?}"),
        }
    }
    assert_eq!(message_text(&chat_messages[0]), "first");
    assert_eq!(message_text(&chat_messages[1]), "second");
    assert!(!chat_messages[0].coalesced);
    assert!(
        chat_messages[1].coalesced,
        "system event between same-sender chat messages must not break coalescing"
    );

    engine.shutdown();
    server.shutdown();
}
