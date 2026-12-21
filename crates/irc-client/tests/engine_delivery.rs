//! Deterministic offline tests for outgoing message delivery states
//! (pending / echo confirmation / error / retry) — TASK-05.08.
//!
//! All tests use loopback `127.0.0.1:0` servers only — zero internet access.

#![forbid(unsafe_code)]
#![allow(clippy::expect_used)]

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use irc_client::transport::TlsMode;
use irc_client::{Engine, EngineConfig, EngineServerConfig};
use irc_core::{
    ChannelId, Command, ConnectionState, DeliveryState, Event, MsgId, NoticeSeverity, ServerId,
};
use irc_testkit::{MockConfig, MockIrcServer};

const TIMEOUT: Duration = Duration::from_secs(10);
const ECHO_CAPS: &str =
    "multi-prefix message-tags server-time echo-message batch draft/chathistory";
const NO_ECHO_CAPS: &str = "multi-prefix message-tags server-time batch draft/chathistory";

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

fn flat_text(message: &irc_core::ChatMessageView) -> String {
    message
        .spans
        .iter()
        .map(|span| span.text.as_str())
        .collect()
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

fn join_and_wait(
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
            None => panic!("timed out waiting for channel {name} in ChannelListUpdated"),
        }
    }
}

fn spawn_engine(server: &MockIrcServer, id: u32) -> Engine {
    Engine::spawn(
        EngineConfig::default(),
        vec![server_config(id, server.addr().port(), "alice")],
    )
    .expect("spawn engine")
}

#[test]
fn echo_message_marks_pending_then_sent_without_duplicate() {
    let server = MockIrcServer::spawn_with(MockConfig {
        caps: ECHO_CAPS.to_owned(),
        echo_privmsg: true,
        ..MockConfig::default()
    })
    .expect("spawn mock server");
    let engine = spawn_engine(&server, 31);
    let mut pending = VecDeque::new();
    wait_registered(&engine, ServerId(31), &mut pending);
    let channel_id = join_and_wait(&engine, ServerId(31), "#delivery", &mut pending);

    engine
        .try_send(Command::SendMessage {
            server_id: ServerId(31),
            channel_id,
            text: "hello echo".to_owned(),
            reply_to: None,
        })
        .expect("enqueue SendMessage");

    let optimistic = wait_for(&engine, &mut pending, TIMEOUT, |event| {
        matches!(
            event,
            Event::MessagesAppended { messages, .. }
                if messages.iter().any(|m| flat_text(m) == "hello echo")
        )
    })
    .expect("optimistic message should be emitted");
    let msg_id = match optimistic {
        Event::MessagesAppended { messages, .. } => {
            let message = messages
                .iter()
                .find(|m| flat_text(m) == "hello echo")
                .expect("outgoing message");
            assert_eq!(message.delivery, Some(DeliveryState::Pending));
            message.id
        }
        other => panic!("unexpected event: {other:?}"),
    };

    let updated = wait_for(&engine, &mut pending, TIMEOUT, |event| {
        matches!(
            event,
            Event::MessageDeliveryUpdated {
                msg_id: id,
                delivery: DeliveryState::Sent,
                ..
            } if *id == msg_id
        )
    })
    .expect("echo should confirm delivery");
    match updated {
        Event::MessageDeliveryUpdated {
            server_id,
            channel_id: event_channel,
            msg_id: event_msg,
            server_msgid,
            delivery,
        } => {
            assert_eq!(server_id, ServerId(31));
            assert_eq!(event_channel, channel_id);
            assert_eq!(event_msg, msg_id);
            assert_eq!(server_msgid.as_deref(), Some("mock-echo-1"));
            assert_eq!(delivery, DeliveryState::Sent);
        }
        other => panic!("unexpected event: {other:?}"),
    }

    // The echoed PRIVMSG must not produce a second timeline entry.
    let drain_deadline = Instant::now() + Duration::from_millis(150);
    while let Some(remaining) = drain_deadline.checked_duration_since(Instant::now()) {
        let Some(event) = next_event(&engine, &mut pending, remaining) else {
            break;
        };
        if let Event::MessagesAppended { messages, .. } = event {
            assert!(
                messages.iter().all(|m| flat_text(m) != "hello echo"),
                "echo must not duplicate the outgoing message"
            );
        }
    }

    engine.shutdown();
    server.shutdown();
}

#[test]
fn without_echo_cap_marks_sent_optimistically() {
    let server = MockIrcServer::spawn_with(MockConfig {
        caps: NO_ECHO_CAPS.to_owned(),
        ..MockConfig::default()
    })
    .expect("spawn mock server");
    let engine = spawn_engine(&server, 32);
    let mut pending = VecDeque::new();
    wait_registered(&engine, ServerId(32), &mut pending);
    let channel_id = join_and_wait(&engine, ServerId(32), "#optimistic", &mut pending);

    engine
        .try_send(Command::SendMessage {
            server_id: ServerId(32),
            channel_id,
            text: "optimistic".to_owned(),
            reply_to: None,
        })
        .expect("enqueue SendMessage");

    let optimistic = wait_for(&engine, &mut pending, TIMEOUT, |event| {
        matches!(
            event,
            Event::MessagesAppended { messages, .. }
                if messages.iter().any(|m| flat_text(m) == "optimistic")
        )
    })
    .expect("optimistic message should be emitted");
    match optimistic {
        Event::MessagesAppended { messages, .. } => {
            let message = messages
                .iter()
                .find(|m| flat_text(m) == "optimistic")
                .expect("outgoing message");
            assert_eq!(message.delivery, Some(DeliveryState::Sent));
        }
        other => panic!("unexpected event: {other:?}"),
    }

    // No pending timeout or update should fire for an optimistic sent message.
    let drain_deadline = Instant::now() + Duration::from_millis(120);
    while let Some(remaining) = drain_deadline.checked_duration_since(Instant::now()) {
        let Some(event) = next_event(&engine, &mut pending, remaining) else {
            break;
        };
        assert!(
            !matches!(event, Event::MessageDeliveryUpdated { .. }),
            "without echo-message no delivery update should be emitted"
        );
    }

    engine.shutdown();
    server.shutdown();
}

#[test]
fn numeric_error_marks_failed_and_emits_notice() {
    let server = MockIrcServer::spawn_with(MockConfig {
        caps: ECHO_CAPS.to_owned(),
        fail_privmsg_with_numeric: Some(404),
        ..MockConfig::default()
    })
    .expect("spawn mock server");
    let engine = spawn_engine(&server, 33);
    let mut pending = VecDeque::new();
    wait_registered(&engine, ServerId(33), &mut pending);
    let channel_id = join_and_wait(&engine, ServerId(33), "#reject", &mut pending);

    engine
        .try_send(Command::SendMessage {
            server_id: ServerId(33),
            channel_id,
            text: "will fail".to_owned(),
            reply_to: None,
        })
        .expect("enqueue SendMessage");

    let msg_id = match wait_for(&engine, &mut pending, TIMEOUT, |event| {
        matches!(
            event,
            Event::MessagesAppended { messages, .. }
                if messages.iter().any(|m| flat_text(m) == "will fail")
        )
    })
    .expect("optimistic message should be emitted")
    {
        Event::MessagesAppended { messages, .. } => {
            let message = messages
                .iter()
                .find(|m| flat_text(m) == "will fail")
                .expect("outgoing message");
            assert_eq!(message.delivery, Some(DeliveryState::Pending));
            message.id
        }
        other => panic!("unexpected event: {other:?}"),
    };

    let failed = wait_for(&engine, &mut pending, TIMEOUT, |event| {
        matches!(
            event,
            Event::MessageDeliveryUpdated {
                msg_id: id,
                delivery: DeliveryState::Failed,
                ..
            } if *id == msg_id
        )
    })
    .expect("404 should mark the pending message as failed");
    match failed {
        Event::MessageDeliveryUpdated {
            server_msgid,
            delivery,
            ..
        } => {
            assert_eq!(server_msgid, None);
            assert_eq!(delivery, DeliveryState::Failed);
        }
        other => panic!("unexpected event: {other:?}"),
    }

    let notice = wait_for(&engine, &mut pending, TIMEOUT, |event| {
        matches!(event, Event::UserFriendlyNotice { severity, title, .. }
            if *severity == NoticeSeverity::Error && title == "Message not delivered")
    })
    .expect("delivery failure should emit a human-friendly notice");
    match notice {
        Event::UserFriendlyNotice { body, .. } => {
            assert!(body.contains("#reject"), "notice body: {body}");
        }
        other => panic!("unexpected event: {other:?}"),
    }

    engine.shutdown();
    server.shutdown();
}

#[test]
fn fail_privmsg_marks_failed_and_emits_notice() {
    let server = MockIrcServer::spawn_with(MockConfig {
        caps: ECHO_CAPS.to_owned(),
        fail_privmsg_with_fail: true,
        ..MockConfig::default()
    })
    .expect("spawn mock server");
    let engine = spawn_engine(&server, 34);
    let mut pending = VecDeque::new();
    wait_registered(&engine, ServerId(34), &mut pending);
    let channel_id = join_and_wait(&engine, ServerId(34), "#fail", &mut pending);

    engine
        .try_send(Command::SendMessage {
            server_id: ServerId(34),
            channel_id,
            text: "standard reply".to_owned(),
            reply_to: None,
        })
        .expect("enqueue SendMessage");

    let msg_id = match wait_for(&engine, &mut pending, TIMEOUT, |event| {
        matches!(
            event,
            Event::MessagesAppended { messages, .. }
                if messages.iter().any(|m| flat_text(m) == "standard reply")
        )
    })
    .expect("optimistic message should be emitted")
    {
        Event::MessagesAppended { messages, .. } => {
            messages
                .iter()
                .find(|m| flat_text(m) == "standard reply")
                .expect("outgoing message")
                .id
        }
        other => panic!("unexpected event: {other:?}"),
    };

    let mut saw_failed = false;
    let mut saw_notice = false;
    let deadline = Instant::now() + TIMEOUT;
    while !(saw_failed && saw_notice) {
        let remaining = deadline
            .checked_duration_since(Instant::now())
            .expect("FAIL PRIVMSG should mark failed and emit an error notice");
        match next_event(&engine, &mut pending, remaining) {
            Some(Event::MessageDeliveryUpdated {
                msg_id: id,
                delivery: DeliveryState::Failed,
                ..
            }) if id == msg_id => saw_failed = true,
            Some(Event::UserFriendlyNotice {
                severity, title, ..
            }) if severity == NoticeSeverity::Error && title.contains("PRIVMSG failed") => {
                saw_notice = true;
            }
            Some(_) => {}
            None => panic!("FAIL PRIVMSG should mark failed and emit an error notice"),
        }
    }

    engine.shutdown();
    server.shutdown();
}

#[test]
fn retry_creates_new_msg_id_while_old_stays_failed() {
    let server = MockIrcServer::spawn_with(MockConfig {
        caps: ECHO_CAPS.to_owned(),
        fail_privmsg_with_numeric: Some(404),
        ..MockConfig::default()
    })
    .expect("spawn mock server");
    let engine = spawn_engine(&server, 35);
    let mut pending = VecDeque::new();
    wait_registered(&engine, ServerId(35), &mut pending);
    let channel_id = join_and_wait(&engine, ServerId(35), "#retry", &mut pending);

    engine
        .try_send(Command::SendMessage {
            server_id: ServerId(35),
            channel_id,
            text: "retry me".to_owned(),
            reply_to: None,
        })
        .expect("enqueue first SendMessage");

    let first_id: MsgId = match wait_for(&engine, &mut pending, TIMEOUT, |event| {
        matches!(
            event,
            Event::MessagesAppended { messages, .. }
                if messages.iter().any(|m| flat_text(m) == "retry me")
        )
    })
    .expect("first optimistic message should be emitted")
    {
        Event::MessagesAppended { messages, .. } => {
            messages
                .iter()
                .find(|m| flat_text(m) == "retry me")
                .expect("first outgoing message")
                .id
        }
        other => panic!("unexpected event: {other:?}"),
    };
    wait_for(&engine, &mut pending, TIMEOUT, |event| {
        matches!(
            event,
            Event::MessageDeliveryUpdated {
                msg_id: id,
                delivery: DeliveryState::Failed,
                ..
            } if *id == first_id
        )
    })
    .expect("first message should fail");

    // UI retry sends a brand new SendMessage with the same text.
    engine
        .try_send(Command::SendMessage {
            server_id: ServerId(35),
            channel_id,
            text: "retry me".to_owned(),
            reply_to: None,
        })
        .expect("enqueue retry SendMessage");

    let second_id = match wait_for(&engine, &mut pending, TIMEOUT, |event| {
        matches!(
            event,
            Event::MessagesAppended { messages, .. }
                if messages.iter().any(|m| flat_text(m) == "retry me")
        )
    })
    .expect("retry should append a new message")
    {
        Event::MessagesAppended { messages, .. } => {
            let message = messages
                .iter()
                .find(|m| flat_text(m) == "retry me")
                .expect("retry message");
            assert_eq!(message.delivery, Some(DeliveryState::Pending));
            message.id
        }
        other => panic!("unexpected event: {other:?}"),
    };
    assert_ne!(second_id, first_id, "retry must use a new MsgId");

    let second_failed = wait_for(&engine, &mut pending, TIMEOUT, |event| {
        matches!(
            event,
            Event::MessageDeliveryUpdated {
                msg_id: id,
                delivery: DeliveryState::Failed,
                ..
            } if *id == second_id
        )
    });
    assert!(
        second_failed.is_some(),
        "retry failure targets the new MsgId"
    );

    engine.shutdown();
    server.shutdown();
}
