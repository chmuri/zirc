//! Deterministic offline E2E tests for the extended slash-command set
//! (TASK-06.03): `/query`, `/ignore`, `/unignore`, `/ban`, `/list`,
//! `/raw`, `/quote`, `/notice`, `/help`.

#![forbid(unsafe_code)]
#![allow(clippy::expect_used)]

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use irc_client::transport::TlsMode;
use irc_client::{ConfigSink, Engine, EngineConfig, EngineServerConfig};
use irc_core::{
    ChannelId, Command, ConfigPatch, ConnectionState, Event, MessagesPatch, NoticeSeverity,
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

impl ConfigSink for RecordingSink {
    fn save(&self, patch: &ConfigPatch) -> Result<(), String> {
        self.saved
            .lock()
            .map_err(|_| "sink lock poisoned".to_owned())?
            .push(patch.clone());
        Ok(())
    }
}

#[test]
fn slash_query_opens_dm_buffer_without_sending_privmsg() {
    let server = MockIrcServer::spawn().expect("spawn mock server");
    let engine = Engine::spawn(
        EngineConfig::default(),
        vec![server_config(1, server.addr().port(), "alice")],
    )
    .expect("spawn engine");
    let mut pending = VecDeque::new();
    wait_registered_nick(&engine, ServerId(1), "alice", &mut pending);
    server.clear_recorded_commands();

    send_slash(&engine, ServerId(1), None, "/query bob");
    let deadline = Instant::now() + TIMEOUT;
    let mut opened = false;
    while let Some(remaining) = deadline.checked_duration_since(Instant::now()) {
        if let Some(Event::ChannelListUpdated { channels, .. }) =
            next_event(&engine, &mut pending, remaining)
        {
            if channels
                .iter()
                .any(|channel| channel.name == "bob" && channel.is_direct)
            {
                opened = true;
                break;
            }
        }
    }
    assert!(opened, "/query should open a direct-message buffer");
    thread::sleep(Duration::from_millis(80));
    assert!(
        !server
            .recorded_commands()
            .iter()
            .any(|line| line.starts_with("PRIVMSG bob")),
        "/query must not send a PRIVMSG: {:?}",
        server.recorded_commands()
    );

    send_slash(&engine, ServerId(1), None, "/query");
    let body = wait_notice(
        &engine,
        &mut pending,
        NoticeSeverity::Warning,
        "Slash command error",
    );
    assert!(body.contains("query") && body.contains("target"), "{body}");

    engine.shutdown();
    server.shutdown();
}

#[test]
fn slash_ignore_unignore_filters_messages_and_persists_config() {
    let server = MockIrcServer::spawn_with(MockConfig {
        names_on_join: vec!["@alice".to_owned(), "bob".to_owned(), "carol".to_owned()],
        post_join_lines: vec![
            ":bob!b@mock PRIVMSG #slash :from-bob".to_owned(),
            ":carol!c@mock PRIVMSG #slash :from-carol".to_owned(),
        ],
        ..MockConfig::default()
    })
    .expect("spawn mock server");
    let sink = Arc::new(RecordingSink::default());
    let engine = Engine::spawn_with_sink(
        EngineConfig::default(),
        vec![server_config(2, server.addr().port(), "alice")],
        Arc::clone(&sink) as Arc<dyn ConfigSink>,
    )
    .expect("spawn engine");
    let mut pending = VecDeque::new();
    wait_registered_nick(&engine, ServerId(2), "alice", &mut pending);

    // Ignoring your own nickname is rejected without persisting anything.
    send_slash(&engine, ServerId(2), None, "/ignore ALICE");
    let self_body = wait_notice(
        &engine,
        &mut pending,
        NoticeSeverity::Warning,
        "Cannot ignore yourself",
    );
    assert!(self_body.contains("own"), "{self_body}");
    assert!(sink.saved.lock().expect("sink lock").is_empty());

    send_slash(&engine, ServerId(2), None, "/IGNORE Bob");
    let ignore_body = wait_notice(&engine, &mut pending, NoticeSeverity::Info, "Ignored users");
    assert!(ignore_body.contains("bob"), "{ignore_body}");
    wait_for(&engine, &mut pending, TIMEOUT, |event| {
        matches!(event, Event::ConfigUpdated { revision: 1 })
    })
    .expect("ignore should emit ConfigUpdated");
    {
        let saved = sink.saved.lock().expect("sink lock");
        assert_eq!(saved.len(), 1);
        let messages: &MessagesPatch = saved[0]
            .messages
            .as_ref()
            .expect("messages patch should be present");
        assert_eq!(messages.ignored, Some(vec!["bob".to_owned()]));
    }

    engine
        .try_send(Command::JoinChannel {
            server_id: ServerId(2),
            name: "#slash".to_owned(),
            key: None,
        })
        .expect("enqueue join");
    let _channel_id = wait_for_channel_named(&engine, ServerId(2), "#slash", &mut pending);

    let mut saw_bob = false;
    let saw_carol = wait_for(&engine, &mut pending, TIMEOUT, |event| {
        if let Event::MessagesAppended { messages, .. } = event {
            if messages.iter().any(|message| message.sender == "bob") {
                saw_bob = true;
            }
            messages.iter().any(|message| {
                message.sender == "carol"
                    && message
                        .spans
                        .iter()
                        .any(|span| span.text.contains("from-carol"))
            })
        } else {
            false
        }
    })
    .is_some();
    assert!(saw_carol, "carol's message should be delivered");
    assert!(!saw_bob, "ignored bob message must be filtered");

    send_slash(&engine, ServerId(2), None, "/unignore bob");
    let unignore_body = wait_notice(&engine, &mut pending, NoticeSeverity::Info, "Ignored users");
    assert!(
        unignore_body.contains("No longer ignoring bob"),
        "{unignore_body}"
    );
    wait_for(&engine, &mut pending, TIMEOUT, |event| {
        matches!(event, Event::ConfigUpdated { revision: 2 })
    })
    .expect("unignore should emit ConfigUpdated");
    {
        let saved = sink.saved.lock().expect("sink lock");
        assert_eq!(saved.len(), 2);
        assert_eq!(
            saved[1]
                .messages
                .as_ref()
                .and_then(|messages| messages.ignored.clone()),
            Some(Vec::new())
        );
    }

    // Joining another channel re-triggers the mock post-join lines targeting
    // `#slash`, so bob's message should now reach the existing buffer.
    engine
        .try_send(Command::JoinChannel {
            server_id: ServerId(2),
            name: "#after".to_owned(),
            key: None,
        })
        .expect("enqueue second join");
    let bob_delivered = wait_for(&engine, &mut pending, TIMEOUT, |event| {
        matches!(
            event,
            Event::MessagesAppended { messages, .. }
                if messages.iter().any(|message| {
                    message.sender == "bob"
                        && message
                            .spans
                            .iter()
                            .any(|span| span.text.contains("from-bob"))
                })
        )
    })
    .is_some();
    assert!(bob_delivered, "unignored bob message should be delivered");

    engine.shutdown();
    server.shutdown();
}

#[test]
fn slash_ban_requires_operator_status() {
    let server = MockIrcServer::spawn_with(MockConfig {
        names_on_join: vec!["alice".to_owned(), "bob".to_owned()],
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
    engine
        .try_send(Command::JoinChannel {
            server_id: ServerId(3),
            name: "#noop".to_owned(),
            key: None,
        })
        .expect("enqueue join");
    let channel_id = wait_for_channel_named(&engine, ServerId(3), "#noop", &mut pending);
    wait_for(
        &engine,
        &mut pending,
        TIMEOUT,
        |event| matches!(event, Event::MembersDelta { added, .. } if !added.is_empty()),
    )
    .expect("names should populate channel members");
    server.clear_recorded_commands();

    send_slash(
        &engine,
        ServerId(3),
        Some(channel_id),
        "/ban #noop *!*@bad.example",
    );
    let denial = wait_notice(
        &engine,
        &mut pending,
        NoticeSeverity::Warning,
        "Permission denied",
    );
    assert!(denial.contains("+o"), "{denial}");
    thread::sleep(Duration::from_millis(80));
    assert!(
        !server
            .recorded_commands()
            .iter()
            .any(|line| line.starts_with("MODE ")),
        "non-operators must not emit MODE +b: {:?}",
        server.recorded_commands()
    );

    engine.shutdown();
    server.shutdown();
}

#[test]
fn slash_ban_sends_mode_for_operator() {
    let server = MockIrcServer::spawn_with(MockConfig {
        names_on_join: vec!["@alice".to_owned(), "bob".to_owned()],
        ..MockConfig::default()
    })
    .expect("spawn mock server");
    let engine = Engine::spawn(
        EngineConfig::default(),
        vec![server_config(4, server.addr().port(), "alice")],
    )
    .expect("spawn engine");
    let mut pending = VecDeque::new();
    wait_registered_nick(&engine, ServerId(4), "alice", &mut pending);
    engine
        .try_send(Command::JoinChannel {
            server_id: ServerId(4),
            name: "#ops".to_owned(),
            key: None,
        })
        .expect("enqueue join");
    let channel_id = wait_for_channel_named(&engine, ServerId(4), "#ops", &mut pending);
    wait_for(&engine, &mut pending, TIMEOUT, |event| {
        matches!(event, Event::MembersDelta { added, .. } if added.iter().any(|member| member.nick == "alice"))
    })
    .expect("names should populate channel members");

    send_slash(
        &engine,
        ServerId(4),
        Some(channel_id),
        "/ban #ops *!*@bad.example",
    );
    assert!(
        wait_for_condition(Duration::from_secs(6), || {
            server
                .recorded_commands()
                .iter()
                .any(|line| line == "MODE #ops +b *!*@bad.example")
        }),
        "missing explicit ban mask: {:?}",
        server.recorded_commands()
    );

    // Targeting a nick bans that nick in the active channel.
    send_slash(&engine, ServerId(4), Some(channel_id), "/ban bob");
    assert!(
        wait_for_condition(Duration::from_secs(6), || {
            server
                .recorded_commands()
                .iter()
                .any(|line| line == "MODE #ops +b bob")
        }),
        "missing default nick ban: {:?}",
        server.recorded_commands()
    );

    engine.shutdown();
    server.shutdown();
}

#[test]
fn slash_list_is_throttled() {
    let server = MockIrcServer::spawn().expect("spawn mock server");
    let engine = Engine::spawn(
        EngineConfig::default(),
        vec![server_config(5, server.addr().port(), "alice")],
    )
    .expect("spawn engine");
    let mut pending = VecDeque::new();
    wait_registered_nick(&engine, ServerId(5), "alice", &mut pending);
    server.clear_recorded_commands();

    send_slash(&engine, ServerId(5), None, "/list rust");
    assert!(
        wait_for_condition(Duration::from_secs(6), || {
            server
                .recorded_commands()
                .iter()
                .any(|line| line == "LIST rust")
        }),
        "missing LIST rust: {:?}",
        server.recorded_commands()
    );
    send_slash(&engine, ServerId(5), None, "/list");
    let body = wait_notice(
        &engine,
        &mut pending,
        NoticeSeverity::Warning,
        "List throttled",
    );
    assert!(body.contains("wait"), "{body}");
    thread::sleep(Duration::from_millis(80));
    let list_count = server
        .recorded_commands()
        .iter()
        .filter(|line| line.starts_with("LIST"))
        .count();
    assert_eq!(list_count, 1, "second LIST must be throttled");

    engine.shutdown();
    server.shutdown();
}

#[test]
fn slash_raw_and_quote_validate_and_send_lines() {
    let server = MockIrcServer::spawn().expect("spawn mock server");
    let engine = Engine::spawn(
        EngineConfig::default(),
        vec![server_config(6, server.addr().port(), "alice")],
    )
    .expect("spawn engine");
    let mut pending = VecDeque::new();

    // Raw lines are blocked before registration.
    send_slash(&engine, ServerId(6), None, "/raw PING :early");
    let body = wait_notice(
        &engine,
        &mut pending,
        NoticeSeverity::Warning,
        "Not connected",
    );
    assert!(body.contains("Raw"), "{body}");
    thread::sleep(Duration::from_millis(50));
    assert!(
        !server
            .recorded_commands()
            .iter()
            .any(|line| line.contains("early"))
    );

    wait_registered_nick(&engine, ServerId(6), "alice", &mut pending);
    server.clear_recorded_commands();

    send_slash(&engine, ServerId(6), None, "/raw PRIVMSG #slash :hello raw");
    let warning = wait_notice(
        &engine,
        &mut pending,
        NoticeSeverity::Warning,
        "Raw IRC line",
    );
    assert!(warning.contains("bypasses"), "{warning}");
    assert!(
        wait_for_condition(Duration::from_secs(6), || {
            server
                .recorded_commands()
                .iter()
                .any(|line| line == "PRIVMSG #slash :hello raw")
        }),
        "missing raw PRIVMSG: {:?}",
        server.recorded_commands()
    );

    send_slash(&engine, ServerId(6), None, "/quote WHOIS bob");
    assert!(
        wait_for_condition(Duration::from_secs(6), || {
            server
                .recorded_commands()
                .iter()
                .any(|line| line == "WHOIS bob")
        }),
        "missing /quote line: {:?}",
        server.recorded_commands()
    );

    // CRLF injection and other control characters are rejected.
    send_slash(&engine, ServerId(6), None, "/raw PING :a\nQUIT :bye");
    let invalid = wait_notice(
        &engine,
        &mut pending,
        NoticeSeverity::Warning,
        "Invalid raw IRC line",
    );
    assert!(invalid.contains("control"), "{invalid}");
    send_slash(&engine, ServerId(6), None, "/quote PING :a\u{0007}b");
    wait_notice(
        &engine,
        &mut pending,
        NoticeSeverity::Warning,
        "Invalid raw IRC line",
    );
    thread::sleep(Duration::from_millis(80));
    assert!(
        !server
            .recorded_commands()
            .iter()
            .any(|line| line.contains("QUIT :bye") || line.contains('\u{0007}')),
        "injected raw line must not be sent: {:?}",
        server.recorded_commands()
    );

    engine.shutdown();
    server.shutdown();
}

#[test]
fn slash_notice_sends_and_validates() {
    let server = MockIrcServer::spawn().expect("spawn mock server");
    let engine = Engine::spawn(
        EngineConfig::default(),
        vec![server_config(7, server.addr().port(), "alice")],
    )
    .expect("spawn engine");
    let mut pending = VecDeque::new();
    wait_registered_nick(&engine, ServerId(7), "alice", &mut pending);
    server.clear_recorded_commands();

    send_slash(&engine, ServerId(7), None, "/notice bob hello world");
    assert!(
        wait_for_condition(Duration::from_secs(6), || {
            server
                .recorded_commands()
                .iter()
                .any(|line| line == "NOTICE bob :hello world")
        }),
        "missing NOTICE: {:?}",
        server.recorded_commands()
    );

    send_slash(&engine, ServerId(7), None, "/notice bob hello\nthere");
    let invalid = wait_notice(
        &engine,
        &mut pending,
        NoticeSeverity::Warning,
        "Invalid notice",
    );
    assert!(invalid.contains("control"), "{invalid}");
    send_slash(&engine, ServerId(7), None, "/notice");
    wait_notice(
        &engine,
        &mut pending,
        NoticeSeverity::Warning,
        "Slash command error",
    );
    thread::sleep(Duration::from_millis(80));
    assert!(
        !server
            .recorded_commands()
            .iter()
            .any(|line| line.contains("there")),
        "injected notice must not be sent: {:?}",
        server.recorded_commands()
    );

    engine.shutdown();
    server.shutdown();
}

#[test]
fn slash_help_lists_commands_details_and_unknown_errors() {
    let server = MockIrcServer::spawn().expect("spawn mock server");
    let engine = Engine::spawn(
        EngineConfig::default(),
        vec![server_config(8, server.addr().port(), "alice")],
    )
    .expect("spawn engine");
    let mut pending = VecDeque::new();

    send_slash(&engine, ServerId(8), None, "/help join");
    let detail = wait_notice(&engine, &mut pending, NoticeSeverity::Info, "Help");
    assert!(
        detail.starts_with("/join") && detail.contains("Join a channel"),
        "{detail}"
    );

    send_slash(&engine, ServerId(8), None, "/help");
    let listing = wait_notice(&engine, &mut pending, NoticeSeverity::Info, "Help");
    for expected in [
        "/join",
        "/query",
        "/ignore",
        "/unignore",
        "/ban",
        "/list",
        "/raw",
        "/quote",
        "/notice",
    ] {
        assert!(
            listing.contains(expected),
            "help missing {expected}: {listing}"
        );
    }

    send_slash(&engine, ServerId(8), None, "/help bogus");
    let help_unknown = wait_notice(
        &engine,
        &mut pending,
        NoticeSeverity::Warning,
        "Slash command error",
    );
    assert!(help_unknown.contains("/bogus") && help_unknown.contains("/help"));

    send_slash(&engine, ServerId(8), None, "/xyz");
    let unknown = wait_notice(
        &engine,
        &mut pending,
        NoticeSeverity::Warning,
        "Slash command error",
    );
    assert!(unknown.contains("/xyz") && unknown.contains("/help"));

    engine.shutdown();
    server.shutdown();
}
