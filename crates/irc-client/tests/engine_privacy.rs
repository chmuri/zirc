//! Offline tests for privacy behaviour (TASK-11.02): ignored users filtering
//! (case-folded and wildcard patterns), log suppression, `/ignore`/`/unignore`
//! persistence, and the outbound typing gate.

#![forbid(unsafe_code)]
#![allow(clippy::expect_used)]

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use irc_client::transport::TlsMode;
use irc_client::{
    ConfigSink, Engine, EngineConfig, EngineHooks, EngineLogRecord, EngineServerConfig, LogSink,
};
use irc_core::{
    ChannelId, Command, ConfigPatch, ConnectionState, Event, MessagesPatch, NoticeSeverity,
    PrivacyPatch, ServerId, TypingState,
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

fn wait_for_channel_named(
    engine: &Engine,
    server_id: ServerId,
    name: &str,
    pending: &mut VecDeque<Event>,
) -> ChannelId {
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

fn send_slash(
    engine: &Engine,
    server_id: ServerId,
    channel_id: Option<ChannelId>,
    raw_input: &str,
) {
    engine
        .try_send(Command::ExecuteSlashCommand {
            server_id,
            channel_id,
            raw_input: raw_input.to_owned(),
        })
        .expect("enqueue ExecuteSlashCommand");
}

fn wait_notice(
    engine: &Engine,
    pending: &mut VecDeque<Event>,
    severity: NoticeSeverity,
    title: &str,
) -> String {
    let event = wait_for(engine, pending, TIMEOUT, |event| {
        matches!(
            event,
            Event::UserFriendlyNotice {
                severity: event_severity,
                title: event_title,
                ..
            } if *event_severity == severity && event_title == title
        )
    })
    .unwrap_or_else(|| panic!("missing notice {title:?}"));
    match event {
        Event::UserFriendlyNotice { body, .. } => body,
        other => panic!("unexpected event: {other:?}"),
    }
}

#[derive(Default)]
struct RecordingSink {
    saved: Mutex<Vec<ConfigPatch>>,
}

impl RecordingSink {
    fn snapshot(&self) -> Vec<ConfigPatch> {
        self.saved.lock().expect("sink lock").clone()
    }
}

impl ConfigSink for RecordingSink {
    fn save(&self, patch: &ConfigPatch) -> Result<(), String> {
        self.saved
            .lock()
            .map_err(|_| "sink lock poisoned".to_owned())?
            .push(patch.clone());
        Ok(())
    }
}

#[derive(Default)]
struct RecordingLogSink {
    records: Mutex<Vec<EngineLogRecord>>,
}

impl RecordingLogSink {
    fn snapshot(&self) -> Vec<EngineLogRecord> {
        self.records.lock().expect("log lock").clone()
    }
}

impl LogSink for RecordingLogSink {
    fn log(&self, record: &EngineLogRecord) {
        self.records.lock().expect("log lock").push(record.clone());
    }
}

#[test]
fn update_config_ignored_filters_messages_notices_typing_and_logging() {
    let server = MockIrcServer::spawn_with(MockConfig {
        caps: "sasl message-tags server-time draft/reply draft/react typing".to_owned(),
        names_on_join: vec![
            "alice".to_owned(),
            "bob".to_owned(),
            "bot123".to_owned(),
            "carol".to_owned(),
        ],
        post_join_lines: vec![
            ":bob!b@mock PRIVMSG #priv :secret-from-bob".to_owned(),
            ":bob!b@mock NOTICE #priv :notice-from-bob".to_owned(),
            ":bot123!x@mock PRIVMSG #priv :from-bot-prefix".to_owned(),
            "@+typing=active :bob!b@mock TAGMSG #priv".to_owned(),
            "@+typing=active :carol!c@mock TAGMSG #priv".to_owned(),
            ":alice!a@mock PRIVMSG #priv :own-message-not-filtered".to_owned(),
            ":carol!c@mock PRIVMSG #priv :from-carol".to_owned(),
        ],
        ..MockConfig::default()
    })
    .expect("spawn mock server");
    let log = Arc::new(RecordingLogSink::default());
    let hooks = EngineHooks::new().with_log_sink(Arc::clone(&log) as Arc<dyn LogSink>);
    let engine = Engine::spawn_with_hooks(
        EngineConfig::default(),
        vec![server_config(1, server.addr().port(), "alice")],
        hooks,
    )
    .expect("spawn engine");
    let mut pending = VecDeque::new();

    // UpdateConfig applies the ignored list immediately (case-folded + `prefix*`).
    // Listing our own nick must never suppress our own messages.
    engine
        .try_send(Command::UpdateConfig {
            patch: Box::new(ConfigPatch {
                messages: Some(MessagesPatch {
                    ignored: Some(vec![
                        "BoB".to_owned(),
                        "bot*".to_owned(),
                        "alice".to_owned(),
                        "  ".to_owned(),
                    ]),
                    ..MessagesPatch::default()
                }),
                ..ConfigPatch::default()
            }),
        })
        .expect("enqueue UpdateConfig");
    wait_for(&engine, &mut pending, TIMEOUT, |event| {
        matches!(event, Event::ConfigUpdated { revision: 1 })
    })
    .expect("UpdateConfig should emit ConfigUpdated");

    wait_registered_nick(&engine, ServerId(1), "alice", &mut pending);
    engine
        .try_send(Command::JoinChannel {
            server_id: ServerId(1),
            name: "#priv".to_owned(),
            key: None,
        })
        .expect("enqueue join");
    let _channel_id = wait_for_channel_named(&engine, ServerId(1), "#priv", &mut pending);

    let mut saw_carol = false;
    let mut saw_own = false;
    let mut saw_carol_typing = false;
    let mut leaked = Vec::new();
    let deadline = Instant::now() + TIMEOUT;
    while let Some(remaining) = deadline.checked_duration_since(Instant::now()) {
        let Some(event) = next_event(&engine, &mut pending, remaining) else {
            break;
        };
        match event {
            Event::MessagesAppended { messages, .. } => {
                for message in &messages {
                    let text: String = message
                        .spans
                        .iter()
                        .map(|span| span.text.as_str())
                        .collect();
                    if message.sender == "carol" && text.contains("from-carol") {
                        saw_carol = true;
                    }
                    if message.sender == "alice" && text.contains("own-message-not-filtered") {
                        saw_own = true;
                    }
                    if message.sender == "bob"
                        || message.sender == "bot123"
                        || text.contains("secret-from-bob")
                        || text.contains("notice-from-bob")
                        || text.contains("from-bot-prefix")
                    {
                        leaked.push(format!("{}: {text}", message.sender));
                    }
                }
            }
            Event::TypingUpdated { active_typers, .. } => {
                if active_typers.iter().any(|nick| nick == "bob") {
                    leaked.push("typing:bob".to_owned());
                }
                if active_typers.iter().any(|nick| nick == "carol") {
                    saw_carol_typing = true;
                }
            }
            _ => {}
        }
        if saw_carol && saw_own && saw_carol_typing {
            // Drain a short grace window so late leaked events would still be caught.
            let grace = Instant::now() + Duration::from_millis(150);
            while let Some(rem) = grace.checked_duration_since(Instant::now()) {
                let Some(event) = next_event(&engine, &mut pending, rem) else {
                    break;
                };
                match event {
                    Event::MessagesAppended { messages, .. } => {
                        for message in &messages {
                            let text: String = message
                                .spans
                                .iter()
                                .map(|span| span.text.as_str())
                                .collect();
                            if message.sender == "bob"
                                || message.sender == "bot123"
                                || text.contains("secret-from-bob")
                                || text.contains("notice-from-bob")
                                || text.contains("from-bot-prefix")
                            {
                                leaked.push(format!("{}: {text}", message.sender));
                            }
                        }
                    }
                    Event::TypingUpdated { active_typers, .. }
                        if active_typers.iter().any(|nick| nick == "bob") =>
                    {
                        leaked.push("typing:bob".to_owned());
                    }
                    _ => {}
                }
            }
            break;
        }
    }
    assert!(saw_carol, "non-ignored carol message should be delivered");
    assert!(saw_own, "own messages must never be filtered");
    assert!(saw_carol_typing, "non-ignored carol typing should arrive");
    assert!(leaked.is_empty(), "ignored content leaked: {leaked:?}");

    let logs = log.snapshot();
    assert!(
        logs.iter().any(|record| record.line.contains("from-carol")),
        "non-ignored messages should still be logged"
    );
    for record in &logs {
        assert!(
            !record.line.contains("secret-from-bob")
                && !record.line.contains("notice-from-bob")
                && !record.line.contains("from-bot-prefix"),
            "ignored message must not be logged: {}",
            record.line
        );
    }

    engine.shutdown();
    server.shutdown();
}

#[test]
fn slash_ignore_prefix_casefolds_persists_and_unignore_restores() {
    let server = MockIrcServer::spawn_with(MockConfig {
        names_on_join: vec![
            "alice".to_owned(),
            "bob".to_owned(),
            "bot123".to_owned(),
            "carol".to_owned(),
        ],
        post_join_lines: vec![
            ":bob!b@mock PRIVMSG #prefix :from-bob".to_owned(),
            ":bot123!x@mock PRIVMSG #prefix :from-bot123".to_owned(),
            ":carol!c@mock PRIVMSG #prefix :from-carol".to_owned(),
        ],
        ..MockConfig::default()
    })
    .expect("spawn mock server");
    let sink = Arc::new(RecordingSink::default());
    let engine = Engine::spawn_with_hooks(
        EngineConfig::default(),
        vec![server_config(2, server.addr().port(), "alice")],
        EngineHooks::new().with_config_sink(Arc::clone(&sink) as Arc<dyn ConfigSink>),
    )
    .expect("spawn engine");
    let mut pending = VecDeque::new();
    wait_registered_nick(&engine, ServerId(2), "alice", &mut pending);

    send_slash(&engine, ServerId(2), None, "/ignore BO*");
    let body = wait_notice(&engine, &mut pending, NoticeSeverity::Info, "Ignored users");
    assert!(body.contains("bo*"), "{body}");
    wait_for(&engine, &mut pending, TIMEOUT, |event| {
        matches!(event, Event::ConfigUpdated { revision: 1 })
    })
    .expect("ignore should emit ConfigUpdated");
    {
        let saved = sink.snapshot();
        assert_eq!(saved.len(), 1);
        assert_eq!(
            saved[0]
                .messages
                .as_ref()
                .and_then(|messages| messages.ignored.clone()),
            Some(vec!["bo*".to_owned()])
        );
    }

    engine
        .try_send(Command::JoinChannel {
            server_id: ServerId(2),
            name: "#prefix".to_owned(),
            key: None,
        })
        .expect("enqueue join");
    let _channel_id = wait_for_channel_named(&engine, ServerId(2), "#prefix", &mut pending);

    let mut saw_carol = false;
    let mut leaked = Vec::new();
    let deadline = Instant::now() + TIMEOUT;
    while let Some(remaining) = deadline.checked_duration_since(Instant::now()) {
        let Some(event) = next_event(&engine, &mut pending, remaining) else {
            break;
        };
        if let Event::MessagesAppended { messages, .. } = event {
            for message in &messages {
                if message.sender == "carol" {
                    saw_carol = true;
                }
                if message.sender == "bob" || message.sender == "bot123" {
                    leaked.push(message.sender.clone());
                }
            }
        }
        if saw_carol {
            break;
        }
    }
    assert!(saw_carol, "carol should be delivered");
    assert!(
        leaked.is_empty(),
        "prefix ignored senders leaked: {leaked:?}"
    );

    // Case-folded `/unignore` removes the pattern and persists the empty list.
    send_slash(&engine, ServerId(2), None, "/unignore Bo*");
    let body = wait_notice(&engine, &mut pending, NoticeSeverity::Info, "Ignored users");
    assert!(body.contains("No longer ignoring Bo*"), "{body}");
    wait_for(&engine, &mut pending, TIMEOUT, |event| {
        matches!(event, Event::ConfigUpdated { revision: 2 })
    })
    .expect("unignore should emit ConfigUpdated");
    {
        let saved = sink.snapshot();
        assert_eq!(saved.len(), 2);
        assert_eq!(
            saved[1]
                .messages
                .as_ref()
                .and_then(|messages| messages.ignored.clone()),
            Some(Vec::new())
        );
    }

    engine.shutdown();
    server.shutdown();
}

#[test]
fn send_typing_toggle_gates_outbound_tagmsg_but_keeps_inbound() {
    let server = MockIrcServer::spawn_with(MockConfig {
        caps: "sasl message-tags server-time draft/reply typing".to_owned(),
        names_on_join: vec!["alice".to_owned(), "bob".to_owned()],
        post_join_lines: vec!["@+typing=active :bob!b@mock TAGMSG #typing".to_owned()],
        ..MockConfig::default()
    })
    .expect("spawn mock server");
    let engine = Engine::spawn_with_hooks(
        EngineConfig::default(),
        vec![server_config(3, server.addr().port(), "alice")],
        EngineHooks::new(),
    )
    .expect("spawn engine");
    let mut pending = VecDeque::new();
    wait_registered_nick(&engine, ServerId(3), "alice", &mut pending);
    engine
        .try_send(Command::JoinChannel {
            server_id: ServerId(3),
            name: "#typing".to_owned(),
            key: None,
        })
        .expect("enqueue join");
    let channel_id = wait_for_channel_named(&engine, ServerId(3), "#typing", &mut pending);

    let inbound = wait_for(&engine, &mut pending, TIMEOUT, |event| {
        matches!(
            event,
            Event::TypingUpdated { active_typers, .. }
                if active_typers.iter().any(|nick| nick == "bob")
        )
    });
    assert!(inbound.is_some(), "inbound +typing must be received");

    server.clear_recorded_commands();
    engine
        .try_send(Command::SendTyping {
            server_id: ServerId(3),
            channel_id,
            state: TypingState::Active,
        })
        .expect("enqueue SendTyping");
    assert!(
        wait_for_condition(TIMEOUT, || server
            .recorded_commands()
            .iter()
            .any(|line| line == "@+typing=active TAGMSG #typing")),
        "enabled send_typing should send a TAGMSG: {:?}",
        server.recorded_commands()
    );

    server.clear_recorded_commands();
    engine
        .try_send(Command::UpdateConfig {
            patch: Box::new(ConfigPatch {
                privacy: Some(PrivacyPatch {
                    send_typing: Some(false),
                    ..PrivacyPatch::default()
                }),
                ..ConfigPatch::default()
            }),
        })
        .expect("enqueue UpdateConfig");
    wait_for(&engine, &mut pending, TIMEOUT, |event| {
        matches!(event, Event::ConfigUpdated { revision: 1 })
    })
    .expect("UpdateConfig should emit ConfigUpdated");
    engine
        .try_send(Command::SendTyping {
            server_id: ServerId(3),
            channel_id,
            state: TypingState::Active,
        })
        .expect("enqueue SendTyping");
    thread::sleep(Duration::from_millis(150));
    assert!(
        !server
            .recorded_commands()
            .iter()
            .any(|line| line.contains("TAGMSG")),
        "disabled send_typing must not send TAGMSG: {:?}",
        server.recorded_commands()
    );

    // Re-enabling restores outbound typing.
    server.clear_recorded_commands();
    engine
        .try_send(Command::UpdateConfig {
            patch: Box::new(ConfigPatch {
                privacy: Some(PrivacyPatch {
                    send_typing: Some(true),
                    ..PrivacyPatch::default()
                }),
                ..ConfigPatch::default()
            }),
        })
        .expect("enqueue UpdateConfig");
    wait_for(&engine, &mut pending, TIMEOUT, |event| {
        matches!(event, Event::ConfigUpdated { revision: 2 })
    })
    .expect("UpdateConfig should emit ConfigUpdated");
    engine
        .try_send(Command::SendTyping {
            server_id: ServerId(3),
            channel_id,
            state: TypingState::Paused,
        })
        .expect("enqueue SendTyping");
    assert!(
        wait_for_condition(TIMEOUT, || server
            .recorded_commands()
            .iter()
            .any(|line| line == "@+typing=paused TAGMSG #typing")),
        "re-enabled send_typing should send TAGMSG: {:?}",
        server.recorded_commands()
    );

    engine.shutdown();
    server.shutdown();
}
