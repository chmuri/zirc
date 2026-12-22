//! Deterministic offline tests for history windowing, `CHATHISTORY`, and
//! `chathistory` batches (TASK-05.05).
//!
//! All tests use loopback `127.0.0.1:0` servers only — zero internet access.

#![forbid(unsafe_code)]
#![allow(clippy::expect_used)]

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use irc_client::transport::TlsMode;
use irc_client::{Engine, EngineConfig, EngineHooks, EngineServerConfig, PlaybackCursorSink};
use irc_core::{ChannelId, Command, ConnectionState, Event, MsgId, ServerId};
use irc_testkit::{FaultScenario, MockConfig, MockIrcServer};

const TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Default)]
struct MemoryPlaybackCursor {
    timestamp_ms: Mutex<Option<u64>>,
}

impl PlaybackCursorSink for MemoryPlaybackCursor {
    fn load_timestamp_ms(&self, _network: &str) -> Option<u64> {
        self.timestamp_ms.lock().ok().and_then(|cursor| *cursor)
    }

    fn store_timestamp_ms(&self, _network: &str, timestamp_ms: u64) {
        if let Ok(mut cursor) = self.timestamp_ms.lock() {
            *cursor = Some(cursor.map_or(timestamp_ms, |value| value.max(timestamp_ms)));
        }
    }
}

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
        std::thread::sleep(Duration::from_millis(10));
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

fn flat_text(message: &irc_core::ChatMessageView) -> String {
    message
        .spans
        .iter()
        .map(|span| span.text.as_str())
        .collect()
}

fn channel_id_from_appended(event: &Event) -> Option<ChannelId> {
    match event {
        Event::MessagesAppended { channel_id, .. } => Some(*channel_id),
        Event::HistoryWindowLoaded { channel_id, .. } => Some(*channel_id),
        _ => None,
    }
}

fn channel_history_caps() -> String {
    "multi-prefix message-tags server-time echo-message batch chathistory".to_owned()
}

#[test]
fn burst_10k_batched_chathistory_emits_history_window() {
    let server = MockIrcServer::spawn_with(MockConfig {
        caps: channel_history_caps(),
        scenario: FaultScenario::BurstOnJoin {
            count: 10_000,
            batched: true,
        },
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
            name: "#burst".to_owned(),
            key: None,
        })
        .expect("enqueue JoinChannel");

    let event = wait_for(&engine, &mut pending, Duration::from_secs(15), |event| {
        matches!(
            event,
            Event::HistoryWindowLoaded { messages, .. }
                if messages.len() == 10_000
                    && flat_text(&messages[0]) == "burst message #0"
                    && flat_text(&messages[9_999]) == "burst message #9999"
        )
    })
    .expect("batched 10k burst should emit HistoryWindowLoaded");
    match event {
        Event::HistoryWindowLoaded {
            messages,
            has_more_before,
            read_marker,
            ..
        } => {
            assert_eq!(messages.len(), 10_000);
            assert!(
                has_more_before,
                "unsolicited chathistory may have older pages"
            );
            assert_eq!(read_marker, None);
        }
        other => panic!("unexpected event: {other:?}"),
    }

    engine.shutdown();
    server.shutdown();
}

#[test]
fn request_history_window_clamps_limit_and_returns_read_marker() {
    let server = MockIrcServer::spawn_with(MockConfig {
        caps: "multi-prefix message-tags server-time echo-message batch".to_owned(),
        scenario: FaultScenario::BurstOnJoin {
            count: 120,
            batched: false,
        },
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
            name: "#hist".to_owned(),
            key: None,
        })
        .expect("enqueue JoinChannel");

    let mut messages = Vec::new();
    let mut channel_id = None;
    let deadline = Instant::now() + TIMEOUT;
    while messages.len() < 120 {
        let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
            panic!("timed out after {} burst messages", messages.len());
        };
        match next_event(&engine, &mut pending, remaining) {
            Some(Event::MessagesAppended {
                channel_id: id,
                messages: chunk,
                ..
            }) => {
                channel_id = Some(id);
                messages.extend(chunk);
            }
            Some(_) => {}
            None => panic!("engine event channel closed during burst"),
        }
    }
    let channel_id = channel_id.expect("channel id");
    assert_eq!(flat_text(&messages[119]), "burst message #119");

    engine
        .try_send(Command::RequestHistoryWindow {
            server_id: ServerId(22),
            channel_id,
            anchor: None,
            limit: 250,
        })
        .expect("enqueue latest window");
    let latest = wait_for(&engine, &mut pending, TIMEOUT, |event| {
        matches!(
            event,
            Event::HistoryWindowLoaded {
                channel_id: id,
                messages: window,
                ..
            } if *id == channel_id
                && window.len() == 100
                && window.last().map(|message| message.id) == Some(messages[119].id)
        )
    })
    .expect("latest history window should arrive");
    match latest {
        Event::HistoryWindowLoaded {
            messages: window_messages,
            has_more_before,
            ..
        } => {
            assert_eq!(window_messages.len(), 100, "limit must clamp to 100");
            assert_eq!(window_messages.last().map(|m| m.id), Some(messages[119].id));
            assert!(has_more_before);
        }
        other => panic!("unexpected event: {other:?}"),
    }

    engine
        .try_send(Command::RequestHistoryWindow {
            server_id: ServerId(22),
            channel_id,
            anchor: Some(messages[60].id),
            limit: 10,
        })
        .expect("enqueue anchored window");
    let anchored = wait_for(&engine, &mut pending, TIMEOUT, |event| {
        matches!(
            event,
            Event::HistoryWindowLoaded {
                channel_id: id,
                messages: window,
                ..
            } if *id == channel_id
                && window.len() == 10
                && window.iter().any(|message| message.id == messages[60].id)
        )
    })
    .expect("anchored history window should arrive");
    match anchored {
        Event::HistoryWindowLoaded {
            messages: window_messages,
            has_more_before,
            ..
        } => {
            assert_eq!(window_messages.len(), 10);
            assert_eq!(window_messages[5].id, messages[60].id);
            assert_eq!(window_messages.first().map(|m| m.id), Some(messages[55].id));
            assert_eq!(window_messages.last().map(|m| m.id), Some(messages[64].id));
            assert!(has_more_before);
        }
        other => panic!("unexpected event: {other:?}"),
    }

    engine
        .try_send(Command::MarkRead {
            server_id: ServerId(22),
            channel_id,
            up_to: messages[42].id,
        })
        .expect("enqueue MarkRead");
    wait_for(&engine, &mut pending, TIMEOUT, |event| {
        matches!(
            event,
            Event::ChannelListUpdated { server_id, channels }
                if *server_id == ServerId(22)
                    && channels
                        .iter()
                        .any(|channel| channel.id == channel_id && channel.unread_count == 0)
        )
    })
    .expect("MarkRead should refresh channel list");

    engine
        .try_send(Command::RequestHistoryWindow {
            server_id: ServerId(22),
            channel_id,
            anchor: None,
            limit: 5,
        })
        .expect("enqueue latest window after mark read");
    let marked = wait_for(&engine, &mut pending, TIMEOUT, |event| {
        matches!(event, Event::HistoryWindowLoaded { channel_id: id, .. } if *id == channel_id)
    })
    .expect("history window after MarkRead should arrive");
    match marked {
        Event::HistoryWindowLoaded { read_marker, .. } => {
            assert_eq!(read_marker, Some(messages[42].id));
        }
        other => panic!("unexpected event: {other:?}"),
    }

    engine.shutdown();
    server.shutdown();
}

#[test]
fn anchor_outside_local_buffer_triggers_chathistory_and_prepends() {
    let server = MockIrcServer::spawn_with(MockConfig {
        caps: channel_history_caps(),
        post_join_lines: vec![
            "@msgid=old-1;time=2026-12-19T18:00:00.000Z :bob!b@mock PRIVMSG #hist :one".to_owned(),
            "@msgid=old-2;time=2026-12-19T18:00:01.000Z :bob!b@mock PRIVMSG #hist :two".to_owned(),
            "@msgid=old-3;time=2026-12-19T18:00:02.000Z :bob!b@mock PRIVMSG #hist :three"
                .to_owned(),
            "@msgid=old-4;time=2026-12-19T18:00:03.000Z :bob!b@mock PRIVMSG #hist :four".to_owned(),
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
            name: "#hist".to_owned(),
            key: None,
        })
        .expect("enqueue JoinChannel");
    let appended = wait_for(&engine, &mut pending, TIMEOUT, |event| {
        matches!(
            event,
            Event::MessagesAppended { messages, .. }
                if messages.iter().any(|m| flat_text(m) == "four")
        )
    })
    .expect("post-join lines should emit MessagesAppended");
    let channel_id = channel_id_from_appended(&appended).expect("channel id");

    // Anchor far outside the local buffer (older than every local message).
    engine
        .try_send(Command::RequestHistoryWindow {
            server_id: ServerId(23),
            channel_id,
            anchor: Some(MsgId(999_999)),
            limit: 10,
        })
        .expect("enqueue out-of-buffer history request");

    assert!(
        wait_for_condition(TIMEOUT, || {
            server
                .recorded_commands()
                .iter()
                .any(|line| line.starts_with("CHATHISTORY BEFORE #hist msgid=old-1 10"))
        }),
        "engine should send CHATHISTORY BEFORE with the oldest local msgid: {:?}",
        server.recorded_commands()
    );

    let response = wait_for(&engine, &mut pending, TIMEOUT, |event| {
        matches!(
            event,
            Event::HistoryWindowLoaded { channel_id: id, messages, .. }
                if *id == channel_id && messages.len() == 2
        )
    })
    .expect("chathistory batch response should emit HistoryWindowLoaded");
    match response {
        Event::HistoryWindowLoaded {
            messages,
            has_more_before,
            ..
        } => {
            assert_eq!(flat_text(&messages[0]), "burst message #0");
            assert_eq!(flat_text(&messages[1]), "burst message #1");
            assert!(!has_more_before, "2 < requested 10 means no more pages");
        }
        other => panic!("unexpected event: {other:?}"),
    }

    // The next request sees the prepended messages in the local scrollback.
    engine
        .try_send(Command::RequestHistoryWindow {
            server_id: ServerId(23),
            channel_id,
            anchor: None,
            limit: 50,
        })
        .expect("enqueue latest window after prepend");
    let latest = wait_for(&engine, &mut pending, TIMEOUT, |event| {
        matches!(event, Event::HistoryWindowLoaded { channel_id: id, .. } if *id == channel_id)
    })
    .expect("latest window should include prepended history");
    match latest {
        Event::HistoryWindowLoaded { messages, .. } => {
            assert_eq!(messages.len(), 6);
            assert_eq!(flat_text(&messages[0]), "burst message #0");
            assert_eq!(flat_text(&messages[5]), "four");
        }
        other => panic!("unexpected event: {other:?}"),
    }

    engine.shutdown();
    server.shutdown();
}

#[test]
fn timestamp_selector_used_when_oldest_message_has_no_msgid() {
    let server = MockIrcServer::spawn_with(MockConfig {
        caps: channel_history_caps(),
        post_join_lines: vec![
            "@time=2026-12-19T18:00:00.000Z :bob!b@mock PRIVMSG #ts :first".to_owned(),
            "@time=2026-12-19T18:00:01.000Z :bob!b@mock PRIVMSG #ts :second".to_owned(),
        ],
        ..MockConfig::default()
    })
    .expect("spawn mock server");
    let engine = Engine::spawn(
        EngineConfig::default(),
        vec![server_config(24, server.addr().port(), "alice")],
    )
    .expect("spawn engine");
    let mut pending = VecDeque::new();
    wait_registered_nick(&engine, ServerId(24), "alice", &mut pending);

    engine
        .try_send(Command::JoinChannel {
            server_id: ServerId(24),
            name: "#ts".to_owned(),
            key: None,
        })
        .expect("enqueue JoinChannel");
    let appended = wait_for(&engine, &mut pending, TIMEOUT, |event| {
        matches!(
            event,
            Event::MessagesAppended { messages, .. }
                if messages.iter().any(|m| flat_text(m) == "second")
        )
    })
    .expect("post-join lines should emit MessagesAppended");
    let channel_id = channel_id_from_appended(&appended).expect("channel id");

    engine
        .try_send(Command::RequestHistoryWindow {
            server_id: ServerId(24),
            channel_id,
            anchor: Some(MsgId(424_242)),
            limit: 5,
        })
        .expect("enqueue out-of-buffer request");

    assert!(
        wait_for_condition(TIMEOUT, || {
            server.recorded_commands().iter().any(|line| {
                line.starts_with("CHATHISTORY BEFORE #ts timestamp=2026-12-19T18:00:00.000Z 5")
            })
        }),
        "expected timestamp selector in CHATHISTORY: {:?}",
        server.recorded_commands()
    );
    let _ = wait_for(
        &engine,
        &mut pending,
        TIMEOUT,
        |event| matches!(event, Event::HistoryWindowLoaded { channel_id: id, .. } if *id == channel_id),
    );

    engine.shutdown();
    server.shutdown();
}

#[test]
fn post_join_chathistory_batch_prepends_and_deduplicates_without_unread() {
    let server = MockIrcServer::spawn_with(MockConfig {
        caps: channel_history_caps(),
        post_join_lines: vec![
            "@msgid=dup-1;time=2026-12-19T18:10:00.000Z :bob!b@mock PRIVMSG #batch :already here"
                .to_owned(),
            "BATCH +hist chathistory #batch".to_owned(),
            "@batch=hist;msgid=hist-1;time=2026-12-19T18:00:00.000Z :bob!b@mock PRIVMSG #batch :older one"
                .to_owned(),
            "@batch=hist;msgid=dup-1;time=2026-12-19T18:00:01.000Z :bob!b@mock PRIVMSG #batch :duplicate"
                .to_owned(),
            "@batch=hist;msgid=hist-2;time=2026-12-19T18:00:02.000Z :bob!b@mock PRIVMSG #batch :older two"
                .to_owned(),
            "BATCH -hist".to_owned(),
        ],
        ..MockConfig::default()
    })
    .expect("spawn mock server");
    let engine = Engine::spawn(
        EngineConfig::default(),
        vec![server_config(25, server.addr().port(), "alice")],
    )
    .expect("spawn engine");
    let mut pending = VecDeque::new();
    wait_registered_nick(&engine, ServerId(25), "alice", &mut pending);

    engine
        .try_send(Command::JoinChannel {
            server_id: ServerId(25),
            name: "#batch".to_owned(),
            key: None,
        })
        .expect("enqueue JoinChannel");

    let mut saw_history = false;
    let mut channel_id = None;
    let deadline = Instant::now() + TIMEOUT;
    while !saw_history {
        let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
            panic!("timed out waiting for HistoryWindowLoaded from chathistory batch");
        };
        match next_event(&engine, &mut pending, remaining) {
            Some(Event::HistoryWindowLoaded {
                channel_id: id,
                messages,
                has_more_before,
                read_marker,
                ..
            }) => {
                assert!(has_more_before);
                assert_eq!(read_marker, None);
                assert_eq!(messages.len(), 2, "duplicate msgid must be dropped");
                assert_eq!(message_ids(&messages), vec!["hist-1", "hist-2"]);
                assert_eq!(flat_text(&messages[0]), "older one");
                assert_eq!(flat_text(&messages[1]), "older two");
                channel_id = Some(id);
                saw_history = true;
            }
            Some(Event::MessagesAppended {
                channel_id: id,
                messages,
                ..
            }) => {
                assert!(
                    messages
                        .iter()
                        .all(|m| m.server_msgid.as_deref() != Some("hist-1")
                            && m.server_msgid.as_deref() != Some("hist-2")),
                    "chathistory batch entries must not be emitted as MessagesAppended"
                );
                channel_id = Some(id);
            }
            Some(_) => {}
            None => {
                panic!("engine event channel closed before chathistory batch completed")
            }
        }
    }
    let channel_id = channel_id.expect("channel id");

    // Subsequent latest window contains the deduplicated prepended history.
    engine
        .try_send(Command::RequestHistoryWindow {
            server_id: ServerId(25),
            channel_id,
            anchor: None,
            limit: 20,
        })
        .expect("enqueue latest window");
    let latest = wait_for(&engine, &mut pending, TIMEOUT, |event| {
        matches!(event, Event::HistoryWindowLoaded { channel_id: id, .. } if *id == channel_id)
    })
    .expect("latest window should arrive");
    match latest {
        Event::HistoryWindowLoaded { messages, .. } => {
            assert_eq!(messages.len(), 3);
            let ids = message_ids(&messages);
            assert_eq!(ids, vec!["hist-1", "hist-2", "dup-1"]);
        }
        other => panic!("unexpected event: {other:?}"),
    }

    engine.shutdown();
    server.shutdown();
}

#[test]
fn znc_playback_is_requested_after_registration_when_capability_is_enabled() {
    let server = MockIrcServer::spawn_with(MockConfig {
        caps: format!("{} znc.in/playback", channel_history_caps()),
        ..MockConfig::default()
    })
    .expect("spawn mock server");
    let engine = Engine::spawn(
        EngineConfig::default(),
        vec![server_config(27, server.addr().port(), "alice")],
    )
    .expect("spawn engine");
    let mut pending = VecDeque::new();
    wait_registered_nick(&engine, ServerId(27), "alice", &mut pending);

    assert!(
        wait_for_condition(TIMEOUT, || {
            server
                .recorded_commands()
                .iter()
                .any(|line| line.starts_with("PRIVMSG *playback :PLAY * "))
        }),
        "Zirc should explicitly request ZNC buffer playback after registration"
    );

    engine.shutdown();
    server.shutdown();
}

#[test]
fn znc_playback_resumes_from_the_durable_cursor_with_a_one_millisecond_overlap() {
    let server = MockIrcServer::spawn_with(MockConfig {
        caps: format!("{} znc.in/playback", channel_history_caps()),
        ..MockConfig::default()
    })
    .expect("spawn mock server");
    let cursor = Arc::new(MemoryPlaybackCursor {
        timestamp_ms: Mutex::new(Some(1_766_313_600_123)),
    });
    let hooks = EngineHooks::default().with_playback_cursor_sink(cursor);
    let engine = Engine::spawn_with_hooks(
        EngineConfig::default(),
        vec![server_config(29, server.addr().port(), "alice")],
        hooks,
    )
    .expect("spawn engine");
    let mut pending = VecDeque::new();
    wait_registered_nick(&engine, ServerId(29), "alice", &mut pending);

    assert!(wait_for_condition(TIMEOUT, || {
        server
            .recorded_commands()
            .iter()
            .any(|line| line == "PRIVMSG *playback :PLAY * 1766313600.122")
    }));

    engine.shutdown();
    server.shutdown();
}

#[test]
fn znc_playback_is_not_requested_without_the_capability() {
    let server = MockIrcServer::spawn_with(MockConfig {
        caps: channel_history_caps(),
        ..MockConfig::default()
    })
    .expect("spawn mock server");
    let engine = Engine::spawn(
        EngineConfig::default(),
        vec![server_config(30, server.addr().port(), "alice")],
    )
    .expect("spawn engine");
    let mut pending = VecDeque::new();
    wait_registered_nick(&engine, ServerId(30), "alice", &mut pending);
    std::thread::sleep(Duration::from_millis(100));

    assert!(
        !server
            .recorded_commands()
            .iter()
            .any(|line| line.starts_with("PRIVMSG *playback :PLAY * "))
    );

    engine.shutdown();
    server.shutdown();
}

#[test]
fn znc_playback_restores_private_messages_and_persists_its_cursor() {
    let playback_message =
        "@batch=pb;time=2026-12-21T10:00:00.123Z :bob!b@mock PRIVMSG alice :missed private message";
    let server = MockIrcServer::spawn_with(MockConfig {
        caps: format!("{} znc.in/playback", channel_history_caps()),
        playback_lines: vec![
            "BATCH +pb znc.in/playback alice".to_owned(),
            playback_message.to_owned(),
            playback_message.to_owned(),
            "BATCH -pb".to_owned(),
        ],
        ..MockConfig::default()
    })
    .expect("spawn mock server");
    let cursor = Arc::new(MemoryPlaybackCursor::default());
    let hooks = EngineHooks::default().with_playback_cursor_sink(cursor.clone());
    let engine = Engine::spawn_with_hooks(
        EngineConfig::default(),
        vec![server_config(28, server.addr().port(), "alice")],
        hooks,
    )
    .expect("spawn engine");
    let mut pending = VecDeque::new();
    engine
        .try_send(Command::ConnectServer {
            server_id: ServerId(28),
        })
        .expect("enqueue ConnectServer");

    let mut registered = false;
    let mut restored = None;
    let deadline = Instant::now() + TIMEOUT;
    while !registered || restored.is_none() {
        let remaining = deadline
            .checked_duration_since(Instant::now())
            .expect("timed out waiting for ZNC playback and registration");
        match next_event(&engine, &mut pending, remaining) {
            Some(Event::ServerStateChanged {
                server_id: ServerId(28),
                state: ConnectionState::Registered { .. },
            }) => registered = true,
            Some(Event::HistoryWindowLoaded {
                channel_id,
                messages,
                ..
            }) if messages
                .iter()
                .any(|message| flat_text(message) == "missed private message") =>
            {
                assert_eq!(channel_id, ChannelId(1));
                assert_eq!(messages.len(), 1, "overlapping playback must deduplicate");
                assert_eq!(messages[0].sender, "bob");
                assert_eq!(flat_text(&messages[0]), "missed private message");
                restored = Some(());
            }
            Some(_) => {}
            None => panic!("engine event channel closed before ZNC playback completed"),
        }
    }
    assert!(cursor.load_timestamp_ms("server-28").is_some());
    assert!(
        server
            .recorded_commands()
            .iter()
            .any(|line| line.starts_with("PRIVMSG *playback :PLAY * 0.000"))
    );

    engine.shutdown();
    server.shutdown();
}

fn message_ids(messages: &[irc_core::ChatMessageView]) -> Vec<&str> {
    messages
        .iter()
        .map(|m| m.server_msgid.as_deref().unwrap_or(""))
        .collect()
}
