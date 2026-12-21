//! Deterministic offline end-to-end test covering the full UI data loop:
//! `MockIrcServer` -> `Engine` -> `EventBatch` -> chunked JSON codec ->
//! payload assertions matching the fields consumed by `app.js` / `chat.js`.
//!
//! All networking is restricted to loopback `127.0.0.1:0` (zero internet access).

#![forbid(unsafe_code)]
#![allow(clippy::expect_used)]

use std::collections::VecDeque;
use std::fs;
use std::path::PathBuf;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use irc_client::transport::TlsMode;
use irc_client::{Engine, EngineConfig, EngineServerConfig};
use irc_core::irc_format::SpanKind;
use irc_core::{
    ChannelId, ChatMessageView, Command, ConnectionState, DisconnectReason, Event, EventBatch,
    NoticeSeverity, ServerId,
};
use irc_store::{
    AppConfig, ServerConfig, StorePaths, UiState, load_config, load_ui_state, save_config,
    save_ui_state,
};
use irc_testkit::{FaultScenario, MockConfig, MockIrcServer};
use irc_ui::json_codec::{
    MAX_ENCODED_FRAME_BYTES, MAX_MESSAGES_PER_FRAME, decode_command_frame,
    encode_event_batch_chunked, validate_json_frame,
};

const TIMEOUT: Duration = Duration::from_secs(2);

/// Temporary base directory removed automatically when the test finishes.
struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn create(label: &str) -> Self {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|duration| duration.as_nanos())
            .unwrap_or(0);
        let path = std::env::temp_dir().join(format!(
            "zirc_ui_e2e_{label}_{}_{nanos}",
            std::process::id()
        ));
        fs::create_dir_all(&path).expect("create temporary test directory");
        Self { path }
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn next_event(
    engine: &Engine,
    pending: &mut VecDeque<Event>,
    batches: &mut Vec<EventBatch>,
    timeout: Duration,
) -> Option<Event> {
    if let Some(event) = pending.pop_front() {
        return Some(event);
    }
    let batch = engine.events().recv_timeout(timeout).ok()?;
    pending.extend(batch.events.iter().cloned());
    batches.push(batch);
    pending.pop_front()
}

fn wait_for<F>(
    engine: &Engine,
    pending: &mut VecDeque<Event>,
    batches: &mut Vec<EventBatch>,
    timeout: Duration,
    mut predicate: F,
) -> Option<Event>
where
    F: FnMut(&Event) -> bool,
{
    let deadline = Instant::now() + timeout;
    loop {
        let remaining = deadline.checked_duration_since(Instant::now())?;
        match next_event(engine, pending, batches, remaining) {
            Some(event) if predicate(&event) => return Some(event),
            Some(_) => {}
            None => return None,
        }
    }
}

fn assert_frame(raw: &str) {
    assert!(
        raw.len() <= MAX_ENCODED_FRAME_BYTES,
        "frame exceeds hard byte limit: {} bytes",
        raw.len()
    );
    validate_json_frame(raw).expect("encoded frame must pass validate_json_frame");
}

fn flat_text(message: &ChatMessageView) -> String {
    message
        .spans
        .iter()
        .map(|span| span.text.as_str())
        .collect()
}

#[test]
fn mock_engine_codec_ui_loop_round_trip() {
    let started = Instant::now();

    let server = MockIrcServer::spawn_with(MockConfig {
        scenario: FaultScenario::BurstOnJoin {
            count: 200,
            batched: true,
        },
        names_on_join: vec![
            "@op".to_owned(),
            "+voice".to_owned(),
            "bot".to_owned(),
            "alice".to_owned(),
        ],
        post_join_lines: vec![
            "@time=2026-12-19T18:00:00.000Z;msgid=e2e-fmt :carol!c@mock PRIVMSG #zirc \
             :\u{0003}04red\u{000f} https://example.org/e2e @alice"
                .to_owned(),
        ],
        ..MockConfig::default()
    })
    .expect("spawn loopback mock server");

    // Temporary config round-trip through irc-store (0600 permissions).
    let tmp = TempDir::create("config");
    let paths = StorePaths::from_base_dir(&tmp.path);
    let config_path = paths.config_file();
    let mut app_config = AppConfig::default();
    let mut server_cfg = ServerConfig::with_defaults("mock");
    server_cfg.name = "Mock".to_owned();
    server_cfg.host = "127.0.0.1".to_owned();
    server_cfg.port = server.addr().port();
    server_cfg.tls = false;
    server_cfg.nick = "alice".to_owned();
    app_config.servers.push(server_cfg);
    save_config(&config_path, &app_config).expect("save temporary config");

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = fs::metadata(&config_path)
            .expect("config metadata")
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o600, "config file must be created with 0600");
    }

    let loaded = load_config(&config_path)
        .expect("load temporary config")
        .config;
    let stored = loaded.servers.first().expect("stored server profile");
    assert!(!stored.tls);
    assert_eq!(stored.host, "127.0.0.1");
    assert_eq!(stored.port, server.addr().port());

    let engine = Engine::spawn(
        EngineConfig::default(),
        vec![EngineServerConfig::new(
            ServerId(1),
            stored.host.clone(),
            stored.port,
            TlsMode::PlainLoopback,
            stored.nick.clone(),
        )],
    )
    .expect("spawn engine coordinator");

    let mut pending = VecDeque::new();
    let mut batches: Vec<EventBatch> = Vec::new();

    engine
        .try_send(Command::ConnectServer {
            server_id: ServerId(1),
        })
        .expect("enqueue ConnectServer");
    wait_for(&engine, &mut pending, &mut batches, TIMEOUT, |event| {
        matches!(
            event,
            Event::ServerStateChanged {
                server_id: ServerId(1),
                state: ConnectionState::Registered { current_nick, .. },
            } if current_nick == "alice"
        )
    })
    .expect("engine should reach Registered(Alice)");

    engine
        .try_send(Command::JoinChannel {
            server_id: ServerId(1),
            name: "#zirc".to_owned(),
            key: None,
        })
        .expect("enqueue JoinChannel");

    let mut burst_event: Option<Event> = None;
    let mut burst_messages: Vec<ChatMessageView> = Vec::new();
    let mut formatted_message: Option<ChatMessageView> = None;
    let mut members_event: Option<Event> = None;
    let mut channel_id: Option<ChannelId> = None;

    let deadline = Instant::now() + TIMEOUT;
    while burst_event.is_none() || formatted_message.is_none() || members_event.is_none() {
        let remaining = deadline
            .checked_duration_since(Instant::now())
            .expect("timed out waiting for join burst, members and formatted message");
        let Some(event) = next_event(&engine, &mut pending, &mut batches, remaining) else {
            panic!("engine event channel closed while waiting for join data");
        };
        match event.clone() {
            Event::HistoryWindowLoaded {
                channel_id: event_channel,
                messages,
                ..
            } => {
                if messages.len() == 200
                    && messages
                        .first()
                        .is_some_and(|message| flat_text(message) == "burst message #0")
                {
                    channel_id = Some(event_channel);
                    burst_messages = messages;
                    burst_event = Some(event);
                } else if let Some(message) = messages
                    .iter()
                    .find(|message| message.server_msgid.as_deref() == Some("e2e-fmt"))
                {
                    channel_id = Some(event_channel);
                    formatted_message = Some(message.clone());
                }
            }
            Event::MessagesAppended {
                channel_id: event_channel,
                messages,
                ..
            } => {
                if let Some(message) = messages
                    .iter()
                    .find(|message| message.server_msgid.as_deref() == Some("e2e-fmt"))
                {
                    channel_id = Some(event_channel);
                    formatted_message = Some(message.clone());
                }
            }
            Event::MembersDelta { added, .. } if added.iter().any(|member| member.nick == "op") => {
                members_event = Some(event);
            }
            _ => {}
        }
    }

    let channel_id = channel_id.expect("channel id should be resolved from #zirc events");
    let burst_event = burst_event.expect("burst HistoryWindowLoaded event");
    let members_event = members_event.expect("NAMES MembersDelta event");
    let formatted_message = formatted_message.expect("formatted mIRC message");

    // Burst payload assertions (200 history messages in one server event).
    assert_eq!(burst_messages.len(), 200);
    assert_eq!(burst_messages[0].sender, "bot");
    assert_eq!(burst_messages[0].sender_key.as_str(), "bot");
    assert_eq!(
        burst_messages[0].kind,
        irc_core::coalesce::MessageKind::Chat
    );
    assert!(!burst_messages[0].coalesced);
    assert!(burst_messages[1].coalesced);
    assert!(burst_messages[0].timestamp_ms > 0);
    assert_eq!(flat_text(&burst_messages[0]), "burst message #0");
    assert_eq!(flat_text(&burst_messages[199]), "burst message #199");
    assert!(
        burst_messages[0]
            .nick_color_hex
            .as_deref()
            .is_some_and(|color| color.starts_with('#') && color.len() == 7)
    );
    assert!(
        burst_messages[0]
            .avatar_data_uri
            .as_deref()
            .is_some_and(|uri| uri.starts_with("data:image/svg+xml;"))
    );

    // mIRC colors, URL and mention spans from the server-originated line.
    assert_eq!(formatted_message.sender, "carol");
    assert_eq!(formatted_message.timestamp_ms, 1_797_703_200_000);
    assert_eq!(
        formatted_message.kind,
        irc_core::coalesce::MessageKind::Chat
    );
    assert!(
        formatted_message
            .spans
            .iter()
            .any(|span| { span.kind == SpanKind::Url && span.text == "https://example.org/e2e" })
    );
    assert!(
        formatted_message
            .spans
            .iter()
            .any(|span| span.style.fg.is_some() && span.text == "red")
    );
    assert!(
        formatted_message
            .spans
            .iter()
            .any(|span| span.kind == SpanKind::Mention && span.text == "@alice")
    );

    // NAMES prefixes are mapped into MemberView.highest_prefix.
    match &members_event {
        Event::MembersDelta { added, .. } => {
            let op = added
                .iter()
                .find(|member| member.nick == "op")
                .expect("op member present");
            assert_eq!(op.highest_prefix, Some('@'));
            let voice = added
                .iter()
                .find(|member| member.nick == "voice")
                .expect("voice member present");
            assert_eq!(voice.highest_prefix, Some('+'));
            let bot = added
                .iter()
                .find(|member| member.nick == "bot")
                .expect("bot member present");
            assert_eq!(bot.highest_prefix, None);
        }
        other => panic!("unexpected members event: {other:?}"),
    }

    // Chunked codec: 200 messages split into frames of at most 50 messages,
    // each frame valid per validate_json_frame.
    let burst_frames = encode_event_batch_chunked(&EventBatch {
        events: vec![burst_event],
    });
    assert!(
        burst_frames.len() >= 4,
        "200 messages must be split into at least 4 frames, got {}",
        burst_frames.len()
    );
    for (index, frame) in burst_frames.iter().enumerate() {
        assert_frame(frame);
        assert!(frame.contains("\"type\":\"history_window_loaded\""));
        assert!(frame.contains("\"spans\""));
        assert!(frame.contains("\"kind\":\"chat\""));
        assert!(frame.contains("\"sender\":\"bot\""));
        assert!(frame.contains("\"timestamp_ms\":"));
        assert!(
            frame.matches("\"sender\":\"bot\"").count() <= MAX_MESSAGES_PER_FRAME,
            "frame {index} carries more than {MAX_MESSAGES_PER_FRAME} messages"
        );
    }
    assert!(
        burst_frames[0].contains("burst message ") && burst_frames[0].contains("#0"),
        "first frame must keep message ordering"
    );
    assert!(
        burst_frames
            .last()
            .is_some_and(|frame| frame.contains("#199")),
        "last frame must keep message ordering"
    );

    let formatted_frames = encode_event_batch_chunked(&EventBatch {
        events: vec![Event::MessagesAppended {
            server_id: ServerId(1),
            channel_id,
            messages: vec![formatted_message],
            unread_delta: 0,
            mention_delta: 0,
        }],
    });
    let formatted_json = formatted_frames.join("\n");
    for frame in &formatted_frames {
        assert_frame(frame);
    }
    for needle in [
        "\"type\":\"messages_appended\"",
        "\"sender\":\"carol\"",
        "\"timestamp_ms\":1797703200000",
        "\"kind\":\"chat\"",
        "\"kind\":\"url\"",
        "\"text\":\"https://example.org/e2e\"",
        "\"kind\":\"mention\"",
        ",\"fg\":\"#",
        "\"avatar_data_uri\":\"data:image/svg+xml;",
        "\"nick_color\":\"#",
    ] {
        assert!(
            formatted_json.contains(needle),
            "encoded message missing {needle}: {formatted_json}"
        );
    }

    let members_frames = encode_event_batch_chunked(&EventBatch {
        events: vec![members_event],
    });
    let members_json = members_frames.join("\n");
    for frame in &members_frames {
        assert_frame(frame);
    }
    for needle in [
        "\"type\":\"members_delta\"",
        "\"nick\":\"op\"",
        "\"highest_prefix\":\"@\"",
        "\"nick\":\"voice\"",
        "\"highest_prefix\":\"+\"",
        "\"is_away\":false",
    ] {
        assert!(
            members_json.contains(needle),
            "encoded members delta missing {needle}: {members_json}"
        );
    }

    // UI command frame -> decode_command_frame -> engine -> SearchChannel result.
    let search_command = decode_command_frame(&format!(
        r#"{{"type":"channel_search","payload":{{"server_id":1,"channel_id":{},"query":"burst message #42","request_id":7,"limit":10}}}}"#,
        channel_id.0
    ))
    .expect("decode channel_search frame");
    assert!(matches!(
        search_command,
        Command::SearchChannel {
            request_id: 7,
            server_id: ServerId(1),
            channel_id: id,
            ..
        } if id == channel_id
    ));
    engine
        .try_send(search_command)
        .expect("enqueue SearchChannel");
    let search_event = wait_for(&engine, &mut pending, &mut batches, TIMEOUT, |event| {
        matches!(event, Event::SearchResults { request_id: 7, .. })
    })
    .expect("SearchResults should arrive");
    match &search_event {
        Event::SearchResults { request_id, hits } => {
            assert_eq!(*request_id, 7);
            assert_eq!(hits.len(), 1);
            assert_eq!(hits[0].msg_id, burst_messages[42].id);
            assert_eq!(hits[0].match_start, 0);
            assert_eq!(hits[0].match_end, "burst message #42".len());
            assert!(hits[0].snippet.contains("burst message #42"));
        }
        other => panic!("unexpected search event: {other:?}"),
    }
    let search_frames = encode_event_batch_chunked(&EventBatch {
        events: vec![search_event],
    });
    for frame in &search_frames {
        assert_frame(frame);
    }
    let search_json = search_frames.join("\n");
    for needle in [
        "\"type\":\"search_results\"",
        "\"request_id\":7",
        "\"hits\"",
        "\"msg_id\":",
        "\"match_start\":0",
        "\"match_end\":",
        "\"snippet\":",
    ] {
        assert!(
            search_json.contains(needle),
            "encoded search results missing {needle}: {search_json}"
        );
    }

    // RequestHistoryWindow around anchor message 100 returns a 10-message window.
    engine
        .try_send(Command::RequestHistoryWindow {
            server_id: ServerId(1),
            channel_id,
            anchor: Some(burst_messages[100].id),
            limit: 10,
        })
        .expect("enqueue RequestHistoryWindow");
    let history_event = wait_for(
        &engine,
        &mut pending,
        &mut batches,
        TIMEOUT,
        |event| matches!(event, Event::HistoryWindowLoaded { channel_id: id, .. } if *id == channel_id),
    )
    .expect("HistoryWindowLoaded should arrive");
    match &history_event {
        Event::HistoryWindowLoaded {
            messages,
            has_more_before,
            ..
        } => {
            assert_eq!(messages.len(), 10);
            assert_eq!(
                messages.first().map(|message| message.id),
                Some(burst_messages[95].id)
            );
            assert_eq!(
                messages.last().map(|message| message.id),
                Some(burst_messages[104].id)
            );
            assert!(*has_more_before);
        }
        other => panic!("unexpected history event: {other:?}"),
    }
    let history_frames = encode_event_batch_chunked(&EventBatch {
        events: vec![history_event],
    });
    for frame in &history_frames {
        assert_frame(frame);
    }
    let history_json = history_frames.join("\n");
    for needle in [
        "\"type\":\"history_window_loaded\"",
        "\"has_more_before\":true",
        "\"count\":10",
        "\"messages\"",
    ] {
        assert!(
            history_json.contains(needle),
            "encoded history window missing {needle}: {history_json}"
        );
    }

    // MarkRead decoded from a UI JSON frame emits ChannelListUpdated with unread 0.
    let last_id = burst_messages[199].id;
    let mark_command = decode_command_frame(&format!(
        r#"{{"type":"mark_read","payload":{{"server_id":1,"channel_id":{},"up_to":"{}"}}}}"#,
        channel_id.0, last_id.0
    ))
    .expect("decode mark_read frame");
    assert_eq!(
        mark_command,
        Command::MarkRead {
            server_id: ServerId(1),
            channel_id,
            up_to: last_id,
        }
    );
    engine.try_send(mark_command).expect("enqueue MarkRead");
    let channel_list_event = wait_for(&engine, &mut pending, &mut batches, TIMEOUT, |event| {
        matches!(
            event,
            Event::ChannelListUpdated { server_id: ServerId(1), channels }
                if channels.iter().any(|channel| channel.id == channel_id
                    && channel.name == "#zirc"
                    && channel.unread_count == 0
                    && channel.mention_count == 0)
        )
    })
    .expect("MarkRead should emit ChannelListUpdated with unread 0");
    let channel_list_frames = encode_event_batch_chunked(&EventBatch {
        events: vec![channel_list_event],
    });
    for frame in &channel_list_frames {
        assert_frame(frame);
    }
    let channel_list_json = channel_list_frames.join("\n");
    for needle in [
        "\"type\":\"channel_list_updated\"",
        "\"name\":\"#zirc\"",
        "\"unread_count\":0",
    ] {
        assert!(
            channel_list_json.contains(needle),
            "encoded channel list missing {needle}: {channel_list_json}"
        );
    }

    // DisconnectServer -> Disconnected(UserRequested).
    engine
        .try_send(Command::DisconnectServer {
            server_id: ServerId(1),
            reason: Some("bye e2e".to_owned()),
        })
        .expect("enqueue DisconnectServer");
    let disconnected = wait_for(&engine, &mut pending, &mut batches, TIMEOUT, |event| {
        matches!(
            event,
            Event::ServerStateChanged {
                server_id: ServerId(1),
                state: ConnectionState::Disconnected {
                    reason: Some(DisconnectReason::UserRequested),
                },
            }
        )
    })
    .expect("DisconnectServer should emit Disconnected(UserRequested)");
    let disconnect_frames = encode_event_batch_chunked(&EventBatch {
        events: vec![disconnected],
    });
    for frame in &disconnect_frames {
        assert_frame(frame);
    }
    let disconnect_json = disconnect_frames.join("\n");
    for needle in [
        "\"type\":\"server_state_changed\"",
        "\"state\":\"disconnected\"",
        "\"type\":\"user_requested\"",
    ] {
        assert!(
            disconnect_json.contains(needle),
            "encoded disconnect missing {needle}: {disconnect_json}"
        );
    }

    // Every EventBatch collected from the engine encodes into valid bounded frames.
    assert!(!batches.is_empty(), "at least one EventBatch was collected");
    let mut all_frames = Vec::new();
    for batch in &batches {
        let frames = encode_event_batch_chunked(batch);
        assert!(!frames.is_empty());
        for frame in frames {
            assert_frame(&frame);
            all_frames.push(frame);
        }
    }
    let combined = all_frames.join("\n");
    assert!(combined.contains("\"state\":\"registered\""));
    assert!(combined.contains("\"type\":\"user_requested\""));
    assert!(
        batches.iter().all(|batch| batch.events.len() <= 64),
        "engine batches must respect the 64-event ceiling"
    );

    // No reconnect/fault notices on the happy path.
    let mut unexpected = Vec::new();
    for batch in &batches {
        for event in &batch.events {
            match event {
                Event::ServerStateChanged {
                    state:
                        ConnectionState::Reconnecting { .. }
                        | ConnectionState::Disconnected { reason: Some(_) }
                        | ConnectionState::Disconnected { reason: None },
                    ..
                } => {}
                Event::UserFriendlyNotice {
                    severity: NoticeSeverity::Error,
                    ..
                } => unexpected.push(event.clone()),
                _ => {}
            }
        }
    }
    assert!(
        unexpected.is_empty(),
        "happy path emitted error notices: {unexpected:?}"
    );
    // Only the final user-requested disconnect is expected.
    let non_user_disconnects = batches
        .iter()
        .flat_map(|batch| batch.events.iter())
        .filter(|event| {
            matches!(
                event,
                Event::ServerStateChanged {
                    state: ConnectionState::Disconnected { reason },
                    ..
                } if *reason != Some(DisconnectReason::UserRequested)
            )
        })
        .count();
    assert_eq!(non_user_disconnects, 0);

    engine.shutdown();
    server.shutdown();

    // Temporary config stays intact (unchanged after the session).
    let reloaded = load_config(&config_path).expect("reload config").config;
    assert_eq!(reloaded.servers.len(), 1);
    assert_eq!(reloaded.servers[0].nick, "alice");

    let elapsed = started.elapsed();
    assert!(
        elapsed < Duration::from_secs(10),
        "E2E scenario exceeded 10 s budget: {elapsed:?}"
    );
}

#[test]
fn fault_notices_encode_to_browser_safe_frames() {
    let started = Instant::now();

    // 433 nickname in use -> warning notice with use_alternate_nick action.
    let nick_server = MockIrcServer::spawn_with(MockConfig {
        scenario: FaultScenario::NickInUse {
            nick: Some("alice".to_owned()),
        },
        ..MockConfig::default()
    })
    .expect("spawn loopback mock server with NickInUse");
    let nick_engine = Engine::spawn(
        EngineConfig::default(),
        vec![EngineServerConfig::new(
            ServerId(11),
            "127.0.0.1",
            nick_server.addr().port(),
            TlsMode::PlainLoopback,
            "alice",
        )],
    )
    .expect("spawn engine coordinator for NickInUse");
    let mut pending = VecDeque::new();
    let mut batches: Vec<EventBatch> = Vec::new();
    nick_engine
        .try_send(Command::ConnectServer {
            server_id: ServerId(11),
        })
        .expect("enqueue ConnectServer");
    let nick_notice = wait_for(&nick_engine, &mut pending, &mut batches, TIMEOUT, |event| {
        matches!(
            event,
            Event::UserFriendlyNotice {
                server_id: Some(ServerId(11)),
                action: Some(irc_core::SuggestedAction::UseAlternateNick(nick)),
                ..
            } if nick == "alice_"
        )
    })
    .expect("433 should emit a notice with UseAlternateNick(alice_)");
    let nick_frames = encode_event_batch_chunked(&EventBatch {
        events: vec![nick_notice],
    });
    assert_eq!(nick_frames.len(), 1, "notice should fit in a single frame");
    assert_frame(&nick_frames[0]);
    for needle in [
        "\"type\":\"user_friendly_notice\"",
        "\"server_id\":11",
        "\"severity\":\"warning\"",
        "\"action\":{\"type\":\"use_alternate_nick\",\"nick\":\"alice_\"}",
    ] {
        assert!(
            nick_frames[0].contains(needle),
            "encoded 433 notice missing {needle}: {}",
            nick_frames[0]
        );
    }
    nick_engine.shutdown();
    nick_server.shutdown();

    // 904 SASL failure -> error notice with edit_credentials action.
    let sasl_server = MockIrcServer::spawn_with(MockConfig {
        scenario: FaultScenario::SaslFail,
        ..MockConfig::default()
    })
    .expect("spawn loopback mock server with SaslFail");
    let sasl_engine = Engine::spawn(
        EngineConfig::default(),
        vec![
            EngineServerConfig::new(
                ServerId(12),
                "127.0.0.1",
                sasl_server.addr().port(),
                TlsMode::PlainLoopback,
                "alice",
            )
            .with_sasl("alice", "wrong"),
        ],
    )
    .expect("spawn engine coordinator for SaslFail");
    let mut pending = VecDeque::new();
    let mut batches: Vec<EventBatch> = Vec::new();
    sasl_engine
        .try_send(Command::ConnectServer {
            server_id: ServerId(12),
        })
        .expect("enqueue ConnectServer");
    let sasl_notice = wait_for(&sasl_engine, &mut pending, &mut batches, TIMEOUT, |event| {
        matches!(
            event,
            Event::UserFriendlyNotice {
                server_id: Some(ServerId(12)),
                action: Some(irc_core::SuggestedAction::EditCredentials(ServerId(12))),
                ..
            }
        )
    })
    .expect("904 should emit a notice with EditCredentials(12)");
    let sasl_frames = encode_event_batch_chunked(&EventBatch {
        events: vec![sasl_notice],
    });
    assert_eq!(sasl_frames.len(), 1, "notice should fit in a single frame");
    assert_frame(&sasl_frames[0]);
    for needle in [
        "\"type\":\"user_friendly_notice\"",
        "\"server_id\":12",
        "\"severity\":\"error\"",
        "\"action\":{\"type\":\"edit_credentials\",\"server_id\":12}",
    ] {
        assert!(
            sasl_frames[0].contains(needle),
            "encoded 904 notice missing {needle}: {}",
            sasl_frames[0]
        );
    }
    assert!(
        !sasl_frames[0].contains("wrong"),
        "encoded notice must never leak SASL credentials"
    );
    wait_for(&sasl_engine, &mut pending, &mut batches, TIMEOUT, |event| {
        matches!(
            event,
            Event::ServerStateChanged {
                server_id: ServerId(12),
                state: ConnectionState::Disconnected {
                    reason: Some(DisconnectReason::SaslFailed),
                },
            }
        )
    })
    .expect("SASL failure should end in Disconnected(SaslFailed)");
    sasl_engine.shutdown();
    sasl_server.shutdown();

    let elapsed = started.elapsed();
    assert!(
        elapsed < Duration::from_secs(10),
        "fault notice E2E scenario exceeded 10 s budget: {elapsed:?}"
    );
}

#[test]
fn ui_state_file_round_trip_feeds_bounded_startup_snapshot() {
    let tmp = TempDir::create("ui_state");
    let paths = StorePaths::from_base_dir(&tmp.path);
    let state_path = paths.ui_state_file();
    assert!(state_path.ends_with("state/ui-state.conf"));

    let mut state = UiState {
        sidebar_width: Some(256),
        context_width: Some(280),
        sidebar_collapsed: Some(false),
        context_collapsed: Some(true),
        collapsed_sections: vec!["channels".to_owned(), "unknown-section".to_owned()],
        rail_order: vec!["libera".to_owned(), "deleted-network".to_owned()],
        last_channel: Some((1, 42)),
        ..UiState::default()
    };
    state
        .drafts
        .insert("1:42".to_owned(), "unsent message".to_owned());
    state
        .drafts
        .insert("1:43".to_owned(), "/join #secret channel-key".to_owned());
    save_ui_state(&state_path, &state).expect("save UI state");

    let loaded = load_ui_state(&state_path);
    assert!(loaded.warning.is_none(), "{:?}", loaded.warning);
    assert_eq!(loaded.state.sidebar_width, Some(256));
    assert_eq!(loaded.state.context_width, Some(280));
    assert_eq!(loaded.state.context_collapsed, Some(true));
    assert_eq!(loaded.state.last_channel, Some((1, 42)));
    assert_eq!(
        loaded.state.drafts.get("1:42").map(String::as_str),
        Some("unsent message")
    );
    assert!(!loaded.state.drafts.contains_key("1:43"));

    let snapshot = irc_core::UiStateSnapshot {
        window: irc_core::UiWindowGeometry {
            width: loaded.state.window.width,
            height: loaded.state.window.height,
            x: loaded.state.window.x,
            y: loaded.state.window.y,
            maximized: loaded.state.window.maximized,
        },
        sidebar_width: loaded.state.sidebar_width,
        context_width: loaded.state.context_width,
        sidebar_collapsed: loaded.state.sidebar_collapsed,
        context_collapsed: loaded.state.context_collapsed,
        collapsed_sections: loaded.state.collapsed_sections.clone(),
        rail_order: loaded.state.rail_order.clone(),
        last_channel: loaded
            .state
            .last_channel
            .map(|(sid, cid)| (ServerId(sid), ChannelId(cid))),
        drafts: loaded.state.drafts.clone(),
        density: loaded.state.density.clone(),
        theme: loaded.state.theme.clone(),
        emoji_recent: loaded.state.emoji_recent.clone(),
        emoji_favorites: loaded.state.emoji_favorites.clone(),
    };
    let frames = encode_event_batch_chunked(&EventBatch {
        events: vec![Event::UiStateSnapshot { state: snapshot }],
    });
    for frame in &frames {
        assert_frame(frame);
    }
    let json = frames.join("\n");
    for needle in [
        "\"type\":\"ui_state_snapshot\"",
        "\"sidebar_width\":256",
        "\"context_width\":280",
        "\"context_collapsed\":true",
        "\"drafts\":{\"1:42\":\"unsent message\"}",
        "\"last_channel\":{\"server_id\":1,\"channel_id\":42}",
    ] {
        assert!(json.contains(needle), "snapshot missing {needle}: {json}");
    }
    assert!(!json.contains("channel-key"));
}
