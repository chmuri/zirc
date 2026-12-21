//! Deterministic offline tests for thread loading, reply sending and the
//! no-`draft/reply` quote fallback (TASK-07.03).
//!
//! All tests use loopback `127.0.0.1:0` mock servers only — zero internet access.

#![forbid(unsafe_code)]
#![allow(clippy::expect_used)]

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use irc_client::transport::TlsMode;
use irc_client::{Engine, EngineConfig, EngineServerConfig};
use irc_core::{ChannelId, ChatMessageView, Command, ConnectionState, Event, MsgId, ServerId};
use irc_testkit::{MockConfig, MockIrcServer};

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

fn wait_condition<F>(timeout: Duration, mut predicate: F) -> bool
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
        std::thread::sleep(Duration::from_millis(10));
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
    .expect("engine should register");
}

fn join_channel(
    engine: &Engine,
    pending: &mut VecDeque<Event>,
    server_id: ServerId,
    name: &str,
) -> ChannelId {
    engine
        .try_send(Command::JoinChannel {
            server_id,
            name: name.to_owned(),
            key: None,
        })
        .expect("enqueue JoinChannel");
    let deadline = Instant::now() + TIMEOUT;
    loop {
        let remaining = deadline
            .checked_duration_since(Instant::now())
            .expect("timed out waiting for ChannelListUpdated");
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

fn collect_channel_messages(
    engine: &Engine,
    pending: &mut VecDeque<Event>,
    channel_id: ChannelId,
    expected: usize,
) -> Vec<ChatMessageView> {
    let mut collected = Vec::new();
    let deadline = Instant::now() + TIMEOUT;
    while collected.len() < expected {
        let remaining = deadline
            .checked_duration_since(Instant::now())
            .expect("timed out waiting for messages");
        match next_event(engine, pending, remaining) {
            Some(Event::MessagesAppended {
                channel_id: id,
                messages,
                ..
            }) if id == channel_id => {
                collected.extend(messages);
            }
            Some(_) => {}
            None => panic!("timed out waiting for {expected} messages"),
        }
    }
    collected
}

fn message_text(message: &ChatMessageView) -> String {
    message
        .spans
        .iter()
        .map(|span| span.text.as_str())
        .collect::<String>()
}

fn open_thread(
    engine: &Engine,
    pending: &mut VecDeque<Event>,
    request_id: u64,
    server_id: ServerId,
    channel_id: ChannelId,
    msg_id: MsgId,
) -> (Option<ChatMessageView>, Vec<ChatMessageView>) {
    engine
        .try_send(Command::OpenThread {
            request_id,
            server_id,
            channel_id,
            msg_id,
        })
        .expect("enqueue OpenThread");
    let event = wait_for(engine, pending, TIMEOUT, |event| {
        matches!(
            event,
            Event::ThreadLoaded { request_id: id, .. } if *id == request_id
        )
    })
    .expect("ThreadLoaded should arrive");
    match event {
        Event::ThreadLoaded { root, replies, .. } => (root, replies),
        other => panic!("unexpected event: {other:?}"),
    }
}

#[test]
fn engine_thread_returns_flat_replies_and_sends_draft_reply() {
    let server = MockIrcServer::spawn_with(MockConfig {
        caps: "multi-prefix message-tags server-time echo-message batch draft/reply".to_owned(),
        post_join_lines: vec![
            "@msgid=root-1;time=2026-12-21T10:00:00.000Z :alice!a@mock PRIVMSG #threads :root message"
                .to_owned(),
            "@+draft/reply=root-1;msgid=child-1;time=2026-12-21T10:00:01.000Z :bob!b@mock PRIVMSG #threads :first reply"
                .to_owned(),
            "@+draft/reply=child-1;msgid=grand-1;time=2026-12-21T10:00:02.000Z :carol!c@mock PRIVMSG #threads :nested reply"
                .to_owned(),
            "@+draft/reply=root-1;msgid=child-2;time=2026-12-21T10:00:03.000Z :dave!d@mock PRIVMSG #threads :second reply"
                .to_owned(),
            "@msgid=lonely-1;time=2026-12-21T10:00:04.000Z :eve!e@mock PRIVMSG #threads :no replies"
                .to_owned(),
        ],
        ..MockConfig::default()
    })
    .expect("spawn mock server");
    let engine = Engine::spawn(
        EngineConfig::default(),
        vec![server_config(1, server.addr().port(), "me")],
    )
    .expect("spawn engine");
    let mut pending = VecDeque::new();
    let server_id = ServerId(1);
    wait_registered(&engine, server_id, "me", &mut pending);
    let channel_id = join_channel(&engine, &mut pending, server_id, "#threads");
    let messages = collect_channel_messages(&engine, &mut pending, channel_id, 5);
    let root = messages
        .iter()
        .find(|message| message.server_msgid.as_deref() == Some("root-1"))
        .expect("root message");
    assert_eq!(message_text(root), "root message");
    let lonely = messages
        .iter()
        .find(|message| message.server_msgid.as_deref() == Some("lonely-1"))
        .expect("lonely message");

    let (thread_root, replies) =
        open_thread(&engine, &mut pending, 7, server_id, channel_id, root.id);
    let thread_root = thread_root.expect("root should be returned");
    assert_eq!(thread_root.server_msgid.as_deref(), Some("root-1"));
    let reply_msgids: Vec<&str> = replies
        .iter()
        .filter_map(|message| message.server_msgid.as_deref())
        .collect();
    assert_eq!(reply_msgids, vec!["child-1", "grand-1", "child-2"]);
    assert!(
        replies
            .iter()
            .any(|message| message.reply_to.as_deref() == Some("child-1"))
    );

    let (empty_root, empty_replies) =
        open_thread(&engine, &mut pending, 8, server_id, channel_id, lonely.id);
    assert!(empty_root.is_some());
    assert!(empty_replies.is_empty());

    let (missing_root, missing_replies) = open_thread(
        &engine,
        &mut pending,
        9,
        server_id,
        channel_id,
        MsgId(99_999),
    );
    assert!(missing_root.is_none());
    assert!(missing_replies.is_empty());

    engine
        .try_send(Command::SendMessage {
            server_id,
            channel_id,
            text: "my thread reply".to_owned(),
            reply_to: Some("root-1".to_owned()),
        })
        .expect("enqueue SendMessage");
    let appended = wait_for(&engine, &mut pending, TIMEOUT, |event| {
        matches!(
            event,
            Event::MessagesAppended { channel_id: id, messages, .. }
                if *id == channel_id
                    && messages.iter().any(|message| {
                        message.reply_to.as_deref() == Some("root-1")
                            && message_text(message) == "my thread reply"
                    })
        )
    })
    .expect("optimistic reply MessagesAppended");
    match appended {
        Event::MessagesAppended { messages, .. } => {
            assert!(
                messages
                    .iter()
                    .any(|message| message.reply_to.as_deref() == Some("root-1"))
            );
        }
        other => panic!("unexpected event: {other:?}"),
    }
    assert!(
        wait_condition(TIMEOUT, || {
            server
                .recorded_commands()
                .iter()
                .any(|line| line == "@+draft/reply=root-1 PRIVMSG #threads :my thread reply")
        }),
        "missing +draft/reply wire line: {:?}",
        server.recorded_commands()
    );
    engine.shutdown();
    server.shutdown();
}

#[test]
fn engine_thread_falls_back_to_quote_without_draft_reply_cap() {
    let server = MockIrcServer::spawn_with(MockConfig {
        caps: "multi-prefix message-tags server-time".to_owned(),
        post_join_lines: vec![
            "@msgid=root-1;time=2026-12-21T10:00:00.000Z :alice!a@mock PRIVMSG #fallback :original text"
                .to_owned(),
        ],
        ..MockConfig::default()
    })
    .expect("spawn mock server");
    let engine = Engine::spawn(
        EngineConfig::default(),
        vec![server_config(1, server.addr().port(), "me")],
    )
    .expect("spawn engine");
    let mut pending = VecDeque::new();
    let server_id = ServerId(1);
    wait_registered(&engine, server_id, "me", &mut pending);
    let channel_id = join_channel(&engine, &mut pending, server_id, "#fallback");
    let messages = collect_channel_messages(&engine, &mut pending, channel_id, 1);
    let root = &messages[0];
    assert_eq!(root.server_msgid.as_deref(), Some("root-1"));

    // Open thread works even without draft/reply (own replies are matched
    // through optimistic reply_to metadata).
    let (thread_root, replies) =
        open_thread(&engine, &mut pending, 13, server_id, channel_id, root.id);
    assert!(thread_root.is_some());
    assert!(replies.is_empty());

    engine
        .try_send(Command::SendMessage {
            server_id,
            channel_id,
            text: "quoted answer".to_owned(),
            reply_to: Some("root-1".to_owned()),
        })
        .expect("enqueue SendMessage");
    let appended = wait_for(&engine, &mut pending, TIMEOUT, |event| {
        matches!(
            event,
            Event::MessagesAppended { channel_id: id, messages, .. }
                if *id == channel_id
                    && messages.iter().any(|message| {
                        message_text(message).contains("quoted answer")
                    })
        )
    })
    .expect("fallback reply MessagesAppended");
    match appended {
        Event::MessagesAppended { messages, .. } => {
            let texts: Vec<String> = messages.iter().map(message_text).collect();
            assert!(
                texts.iter().any(|text| text == "> alice: original text"),
                "missing quote line in {texts:?}"
            );
            assert!(
                texts.iter().any(|text| text == "quoted answer"),
                "missing reply line in {texts:?}"
            );
            assert!(
                messages
                    .iter()
                    .all(|message| message.reply_to.as_deref() == Some("root-1"))
            );
        }
        other => panic!("unexpected event: {other:?}"),
    }
    assert!(
        wait_condition(TIMEOUT, || {
            let recorded = server.recorded_commands();
            recorded
                .iter()
                .any(|line| line == "PRIVMSG #fallback :> alice: original text")
                && recorded
                    .iter()
                    .any(|line| line == "PRIVMSG #fallback :quoted answer")
        }),
        "missing fallback quote wire lines: {:?}",
        server.recorded_commands()
    );
    let recorded = server.recorded_commands();
    assert!(
        !recorded.iter().any(|line| line.contains("+draft/reply")),
        "fallback must not emit +draft/reply tags: {recorded:?}"
    );

    // Local MsgId as reply target also resolves the source for quoting.
    engine
        .try_send(Command::SendMessage {
            server_id,
            channel_id,
            text: "local id answer".to_owned(),
            reply_to: Some(root.id.0.to_string()),
        })
        .expect("enqueue SendMessage");
    let _ = wait_for(&engine, &mut pending, TIMEOUT, |event| {
        matches!(
            event,
            Event::MessagesAppended { channel_id: id, messages, .. }
                if *id == channel_id
                    && messages.iter().any(|message| {
                        message_text(message).contains("local id answer")
                    })
        )
    })
    .expect("local-id fallback MessagesAppended");
    assert!(
        wait_condition(TIMEOUT, || {
            server
                .recorded_commands()
                .iter()
                .any(|line| line == "PRIVMSG #fallback :local id answer")
        }),
        "missing local-id fallback reply: {:?}",
        server.recorded_commands()
    );
    engine.shutdown();
    server.shutdown();
}
