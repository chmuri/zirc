//! Deterministic offline tests for engine message flow, channel state, and
//! typed `irc-client` commands (TASK-01B.02).
//!
//! All tests use loopback `127.0.0.1:0` servers only — zero internet access.

#![forbid(unsafe_code)]
#![allow(clippy::expect_used)]

use std::collections::VecDeque;
use std::io::{self, BufRead, BufReader, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use irc_client::transport::TlsMode;
use irc_client::{Engine, EngineConfig, EngineServerConfig};
use irc_core::irc_format::MAX_FORMAT_INPUT_LEN;
use irc_core::{
    AppearancePatch, ChannelId, ChatMessageView, Command, ConfigPatch, ConnectionState,
    DeliveryState, Event, MessageKind, MessagesPatch, MsgId, NoticeSeverity, SearchScope, ServerId,
    TypingState,
};
use irc_testkit::{FaultScenario, MockConfig, MockIrcServer};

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

// ---------------------------------------------------------------------------
// Scripted loopback server for scenarios not covered by `MockIrcServer`.
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
struct ScriptConfig {
    server_name: String,
    linelen: usize,
    caps: String,
    names: Vec<String>,
    post_join_lines: Vec<String>,
    echo_privmsg: bool,
}

impl Default for ScriptConfig {
    fn default() -> Self {
        Self {
            server_name: "script.zirc.local".to_owned(),
            linelen: 512,
            caps:
                "multi-prefix message-tags server-time echo-message batch draft/chathistory typing draft/react"
                    .to_owned(),
            names: Vec::new(),
            post_join_lines: Vec::new(),
            echo_privmsg: false,
        }
    }
}

struct ScriptServer {
    addr: SocketAddr,
    stop: Arc<AtomicBool>,
    recorded: Arc<Mutex<Vec<String>>>,
    handle: Option<JoinHandle<()>>,
}

impl ScriptServer {
    fn spawn(config: ScriptConfig) -> io::Result<Self> {
        let listener = TcpListener::bind("127.0.0.1:0")?;
        let addr = listener.local_addr()?;
        listener.set_nonblocking(true)?;
        let stop = Arc::new(AtomicBool::new(false));
        let recorded = Arc::new(Mutex::new(Vec::new()));
        let stop_thread = Arc::clone(&stop);
        let recorded_thread = Arc::clone(&recorded);
        let handle = thread::spawn(move || {
            let mut clients: Vec<JoinHandle<()>> = Vec::new();
            while !stop_thread.load(Ordering::Acquire) {
                match listener.accept() {
                    Ok((stream, _)) => {
                        let client_stop = Arc::clone(&stop_thread);
                        let client_recorded = Arc::clone(&recorded_thread);
                        let client_cfg = config.clone();
                        clients.push(thread::spawn(move || {
                            handle_client(stream, &client_cfg, &client_stop, &client_recorded);
                        }));
                    }
                    Err(err) if err.kind() == io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(5));
                    }
                    Err(_) => break,
                }
            }
            for client in clients {
                let _ = client.join();
            }
        });
        Ok(Self {
            addr,
            stop,
            recorded,
            handle: Some(handle),
        })
    }

    fn addr(&self) -> SocketAddr {
        self.addr
    }

    fn recorded_commands(&self) -> Vec<String> {
        match self.recorded.lock() {
            Ok(guard) => guard.clone(),
            Err(poisoned) => poisoned.into_inner().clone(),
        }
    }

    fn shutdown(mut self) {
        self.stop_inner();
    }

    fn stop_inner(&mut self) {
        self.stop.store(true, Ordering::Release);
        let _ = TcpStream::connect_timeout(&self.addr, Duration::from_millis(50));
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for ScriptServer {
    fn drop(&mut self) {
        self.stop_inner();
    }
}

struct ScriptClientState {
    nick: Option<String>,
    user_seen: bool,
    cap_active: bool,
    registered: bool,
    echo_counter: usize,
}

impl ScriptClientState {
    fn new() -> Self {
        Self {
            nick: None,
            user_seen: false,
            cap_active: false,
            registered: false,
            echo_counter: 0,
        }
    }

    fn current_nick(&self) -> &str {
        self.nick.as_deref().unwrap_or("*")
    }
}

fn script_write(stream: &mut TcpStream, line: &str) -> io::Result<()> {
    stream.write_all(line.as_bytes())?;
    stream.write_all(b"\r\n")?;
    stream.flush()
}

fn script_welcome(stream: &mut TcpStream, config: &ScriptConfig, nick: &str) -> io::Result<()> {
    let srv = config.server_name.as_str();
    script_write(
        stream,
        &format!(":{srv} 001 {nick} :Welcome to zirc script network, {nick}"),
    )?;
    script_write(stream, &format!(":{srv} 002 {nick} :Your host is {srv}"))?;
    script_write(
        stream,
        &format!(":{srv} 003 {nick} :This server was created deterministically"),
    )?;
    script_write(stream, &format!(":{srv} 004 {nick} {srv} script-1.0 o o"))?;
    script_write(
        stream,
        &format!(
            ":{srv} 005 {nick} CHANTYPES=# PREFIX=(ov)@+ CASEMAPPING=ascii LINELEN={} :are supported by this server",
            config.linelen
        ),
    )
}

fn maybe_send_welcome(
    stream: &mut TcpStream,
    config: &ScriptConfig,
    state: &mut ScriptClientState,
) -> io::Result<()> {
    if !state.registered && !state.cap_active && state.nick.is_some() && state.user_seen {
        state.registered = true;
        let nick = state.current_nick().to_owned();
        script_welcome(stream, config, &nick)?;
    }
    Ok(())
}

fn send_names(
    stream: &mut TcpStream,
    config: &ScriptConfig,
    nick: &str,
    channel: &str,
) -> io::Result<()> {
    if config.names.is_empty() {
        return Ok(());
    }
    let srv = config.server_name.as_str();
    for chunk in config.names.chunks(150) {
        script_write(
            stream,
            &format!(":{srv} 353 {nick} = {channel} :{}", chunk.join(" ")),
        )?;
    }
    script_write(
        stream,
        &format!(":{srv} 366 {nick} {channel} :End of /NAMES list"),
    )
}

fn handle_client(
    mut stream: TcpStream,
    config: &ScriptConfig,
    stop: &AtomicBool,
    recorded: &Mutex<Vec<String>>,
) {
    let _ = stream.set_read_timeout(Some(Duration::from_millis(50)));
    let _ = stream.set_nodelay(true);
    let Ok(cloned) = stream.try_clone() else {
        return;
    };
    let mut reader = BufReader::new(cloned);
    let mut state = ScriptClientState::new();
    let mut buf = String::new();
    while !stop.load(Ordering::Acquire) {
        buf.clear();
        match reader.read_line(&mut buf) {
            Ok(0) => break,
            Ok(_) => {
                let line = buf.trim_end_matches(['\r', '\n']).to_owned();
                if line.is_empty() {
                    continue;
                }
                if let Ok(mut guard) = recorded.lock() {
                    guard.push(line.clone());
                }
                if handle_script_command(&mut stream, config, &line, &mut state).is_err() {
                    break;
                }
                if line.eq_ignore_ascii_case("QUIT")
                    || line.to_ascii_uppercase().starts_with("QUIT ")
                {
                    break;
                }
            }
            Err(err)
                if err.kind() == io::ErrorKind::WouldBlock
                    || err.kind() == io::ErrorKind::TimedOut =>
            {
                continue;
            }
            Err(_) => break,
        }
    }
}

fn handle_script_command(
    stream: &mut TcpStream,
    config: &ScriptConfig,
    line: &str,
    state: &mut ScriptClientState,
) -> io::Result<()> {
    let srv = config.server_name.as_str();
    let mut parts = line.splitn(3, ' ');
    let cmd = parts.next().unwrap_or("").to_ascii_uppercase();
    let arg1 = parts.next().unwrap_or("");
    let arg2 = parts.next().unwrap_or("");
    match cmd.as_str() {
        "CAP" => match arg1.to_ascii_uppercase().as_str() {
            "LS" => {
                state.cap_active = true;
                script_write(stream, &format!(":{srv} CAP * LS :{}", config.caps))?;
            }
            "REQ" => {
                let req = arg2.strip_prefix(':').unwrap_or(arg2);
                script_write(stream, &format!(":{srv} CAP * ACK :{req}"))?;
            }
            "END" => {
                state.cap_active = false;
                maybe_send_welcome(stream, config, state)?;
            }
            _ => {}
        },
        "NICK" => {
            let requested = arg1.strip_prefix(':').unwrap_or(arg1).to_owned();
            state.nick = Some(requested);
            maybe_send_welcome(stream, config, state)?;
        }
        "USER" => {
            state.user_seen = true;
            maybe_send_welcome(stream, config, state)?;
        }
        "PING" => {
            let token = arg1.strip_prefix(':').unwrap_or(arg1);
            script_write(stream, &format!(":{srv} PONG {srv} :{token}"))?;
        }
        "JOIN" => {
            let channel = arg1.strip_prefix(':').unwrap_or(arg1);
            let nick = state.current_nick().to_owned();
            script_write(stream, &format!(":{nick}!u@mock JOIN {channel}"))?;
            send_names(stream, config, &nick, channel)?;
            for extra in &config.post_join_lines {
                script_write(stream, extra)?;
            }
        }
        "PART" => {
            let channel = arg1.strip_prefix(':').unwrap_or(arg1);
            let nick = state.current_nick().to_owned();
            script_write(stream, &format!(":{nick}!u@mock PART {channel}"))?;
        }
        "PRIVMSG" if config.echo_privmsg => {
            let target = arg1;
            let text = arg2.strip_prefix(':').unwrap_or(arg2);
            let nick = state.current_nick().to_owned();
            state.echo_counter += 1;
            script_write(
                stream,
                &format!(
                    "@msgid=echo-{} :{nick}!u@mock PRIVMSG {target} :{text}",
                    state.echo_counter
                ),
            )?;
            script_write(
                stream,
                &format!(":bob!b@mock PRIVMSG {target} :marker-after-echo"),
            )?;
        }
        _ => {}
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[test]
fn engine_burst_join_search_history_and_quick_switch() {
    let server = MockIrcServer::spawn_with(MockConfig {
        scenario: FaultScenario::BurstOnJoin {
            count: 200,
            batched: true,
        },
        ..MockConfig::default()
    })
    .expect("spawn mock server");
    let engine = Engine::spawn(
        EngineConfig::default(),
        vec![server_config(1, server.addr().port(), "alice")],
    )
    .expect("spawn engine");
    let mut pending = VecDeque::new();
    wait_registered_nick(&engine, ServerId(1), "alice", &mut pending);

    engine
        .try_send(Command::JoinChannel {
            server_id: ServerId(1),
            name: "#burst".to_owned(),
            key: None,
        })
        .expect("enqueue JoinChannel");

    let event = wait_for(&engine, &mut pending, TIMEOUT, |event| {
        matches!(
            event,
            Event::HistoryWindowLoaded { messages, .. }
                if messages.len() == 200
                    && messages[0]
                        .spans
                        .iter()
                        .map(|span| span.text.as_str())
                        .collect::<String>()
                        == "burst message #0"
        )
    })
    .expect("join burst should emit HistoryWindowLoaded with 200 messages");
    let (channel_id, messages) = match event {
        Event::HistoryWindowLoaded {
            channel_id,
            messages,
            ..
        } => (channel_id, messages),
        other => panic!("unexpected event: {other:?}"),
    };
    assert_eq!(messages.len(), 200);
    assert_eq!(messages[0].sender, "bot");
    assert_eq!(messages[0].sender_key.as_str(), "bot");
    assert_eq!(messages[0].kind, irc_core::coalesce::MessageKind::Chat);
    assert!(!messages[0].coalesced);
    assert!(messages[1].coalesced);
    assert!(messages[0].timestamp_ms > 0);
    assert!(!messages[0].spans.is_empty());
    let color = messages[0]
        .nick_color_hex
        .as_deref()
        .expect("nick color should be populated");
    assert!(color.starts_with('#') && color.len() == 7, "color: {color}");
    let avatar = messages[0]
        .avatar_data_uri
        .as_deref()
        .expect("avatar should be populated");
    assert!(
        avatar.starts_with("data:image/svg+xml;"),
        "avatar: {avatar}"
    );
    let flat: String = messages[0]
        .spans
        .iter()
        .map(|span| span.text.as_str())
        .collect();
    assert_eq!(flat, "burst message #0");

    // Local search finds the expected message with byte offsets.
    engine
        .try_send(Command::SearchChannel {
            request_id: 7,
            server_id: ServerId(1),
            channel_id,
            scope: SearchScope::Channel,
            query: "burst message #42".to_owned(),
            limit: 10,
        })
        .expect("enqueue SearchChannel");
    let search = wait_for(&engine, &mut pending, TIMEOUT, |event| {
        matches!(event, Event::SearchResults { request_id: 7, .. })
    })
    .expect("SearchResults should arrive");
    match search {
        Event::SearchResults { hits, .. } => {
            assert_eq!(hits.len(), 1);
            assert_eq!(hits[0].msg_id, messages[42].id);
            assert_eq!(hits[0].match_start, 0);
            assert_eq!(hits[0].match_end, "burst message #42".len());
            assert_eq!(hits[0].snippet_match_start, 0);
            assert_eq!(hits[0].snippet_match_end, "burst message #42".len());
            assert_eq!(hits[0].sender, "bot");
            assert_eq!(hits[0].server_id, Some(ServerId(1)));
            assert_eq!(hits[0].channel_id, Some(channel_id));
            assert_eq!(hits[0].channel_name.as_deref(), Some("#burst"));
        }
        other => panic!("unexpected event: {other:?}"),
    }

    // Anchored history window returns surrounding messages and has_more_before.
    engine
        .try_send(Command::RequestHistoryWindow {
            server_id: ServerId(1),
            channel_id,
            anchor: Some(messages[100].id),
            limit: 10,
        })
        .expect("enqueue RequestHistoryWindow");
    let window = wait_for(&engine, &mut pending, TIMEOUT, |event| {
        matches!(event, Event::HistoryWindowLoaded { channel_id: id, .. } if *id == channel_id)
    })
    .expect("HistoryWindowLoaded should arrive");
    match window {
        Event::HistoryWindowLoaded {
            messages: window_messages,
            has_more_before,
            ..
        } => {
            assert_eq!(window_messages.len(), 10);
            assert_eq!(window_messages.first().map(|m| m.id), Some(messages[95].id));
            assert_eq!(window_messages.last().map(|m| m.id), Some(messages[104].id));
            assert!(has_more_before);
        }
        other => panic!("unexpected event: {other:?}"),
    }

    // Latest window returns the tail.
    engine
        .try_send(Command::RequestHistoryWindow {
            server_id: ServerId(1),
            channel_id,
            anchor: None,
            limit: 5,
        })
        .expect("enqueue latest window");
    let latest = wait_for(&engine, &mut pending, TIMEOUT, |event| {
        matches!(event, Event::HistoryWindowLoaded { channel_id: id, .. } if *id == channel_id)
    })
    .expect("latest HistoryWindowLoaded should arrive");
    match latest {
        Event::HistoryWindowLoaded {
            messages: window_messages,
            has_more_before,
            ..
        } => {
            assert_eq!(window_messages.len(), 5);
            assert_eq!(window_messages.last().map(|m| m.id), Some(messages[199].id));
            assert!(has_more_before);
        }
        other => panic!("unexpected event: {other:?}"),
    }

    // Quick-switch ranks the joined channel.
    engine
        .try_send(Command::QuickSwitchQuery {
            query: "brst".to_owned(),
            limit: 10,
        })
        .expect("enqueue QuickSwitchQuery");
    let quick = wait_for(&engine, &mut pending, TIMEOUT, |event| {
        matches!(event, Event::QuickSwitchResults { .. })
    })
    .expect("QuickSwitchResults should arrive");
    match quick {
        Event::QuickSwitchResults { items } => {
            assert!(items.iter().any(|item| item.label == "#burst"));
        }
        other => panic!("unexpected event: {other:?}"),
    }

    // `/clear` empties the active scrollback and emits a refresh event.
    engine
        .try_send(Command::ExecuteSlashCommand {
            server_id: ServerId(1),
            channel_id: Some(channel_id),
            raw_input: "/clear".to_owned(),
        })
        .expect("enqueue /clear");
    let cleared = wait_for(&engine, &mut pending, TIMEOUT, |event| {
        matches!(event, Event::HistoryWindowLoaded { channel_id: id, messages, .. } if *id == channel_id)
    })
    .expect("clear should refresh history");
    match cleared {
        Event::HistoryWindowLoaded { messages, .. } => assert!(messages.is_empty()),
        other => panic!("unexpected event: {other:?}"),
    }
    engine
        .try_send(Command::RequestHistoryWindow {
            server_id: ServerId(1),
            channel_id,
            anchor: None,
            limit: 5,
        })
        .expect("enqueue history after clear");
    let after_clear = wait_for(&engine, &mut pending, TIMEOUT, |event| {
        matches!(event, Event::HistoryWindowLoaded { channel_id: id, .. } if *id == channel_id)
    })
    .expect("history after clear should arrive");
    match after_clear {
        Event::HistoryWindowLoaded { messages, .. } => assert!(messages.is_empty()),
        other => panic!("unexpected event: {other:?}"),
    }

    engine.shutdown();
    server.shutdown();
}

#[test]
fn engine_burst_10k_keeps_all_messages_and_batches_bounded() {
    let server = MockIrcServer::spawn_with(MockConfig {
        scenario: FaultScenario::BurstOnJoin {
            count: 10_000,
            batched: true,
        },
        ..MockConfig::default()
    })
    .expect("spawn mock server");
    let engine = Engine::spawn(
        EngineConfig::default(),
        vec![server_config(2, server.addr().port(), "alice")],
    )
    .expect("spawn engine");
    let mut pending = VecDeque::new();
    wait_registered_nick(&engine, ServerId(2), "alice", &mut pending);

    engine
        .try_send(Command::JoinChannel {
            server_id: ServerId(2),
            name: "#bench".to_owned(),
            key: None,
        })
        .expect("enqueue JoinChannel");

    let mut total = 0usize;
    let mut max_events_per_batch = 0usize;
    let deadline = Instant::now() + Duration::from_secs(15);
    while total < 10_000 {
        let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
            panic!("timed out after {total} messages");
        };
        let event = match pending.pop_front() {
            Some(event) => event,
            None => {
                let batch = engine
                    .events()
                    .recv_timeout(remaining)
                    .expect("receive batch while draining 10k burst");
                max_events_per_batch = max_events_per_batch.max(batch.events.len());
                pending.extend(batch.events);
                match pending.pop_front() {
                    Some(event) => event,
                    None => continue,
                }
            }
        };
        if let Event::HistoryWindowLoaded { messages, .. } = event {
            total += messages.len();
        }
    }
    assert_eq!(total, 10_000);
    assert!(
        max_events_per_batch <= 64,
        "EventBatch exceeded 64 events: {max_events_per_batch}"
    );

    engine.shutdown();
    server.shutdown();
}

#[test]
fn engine_echo_message_deduplicates_own_echo() {
    let server = ScriptServer::spawn(ScriptConfig {
        echo_privmsg: true,
        post_join_lines: vec![":bot!b@mock PRIVMSG #echo :ready".to_owned()],
        ..ScriptConfig::default()
    })
    .expect("spawn script server");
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
            name: "#echo".to_owned(),
            key: None,
        })
        .expect("enqueue JoinChannel");
    let ready = wait_for(&engine, &mut pending, TIMEOUT, |event| {
        matches!(event, Event::MessagesAppended { messages, .. } if messages.iter().any(|m| m.spans.iter().any(|s| s.text == "ready")))
    })
    .expect("ready marker should arrive");
    let channel_id = match ready {
        Event::MessagesAppended { channel_id, .. } => channel_id,
        other => panic!("unexpected event: {other:?}"),
    };

    engine
        .try_send(Command::SendMessage {
            server_id: ServerId(3),
            channel_id,
            text: "hello echo".to_owned(),
            reply_to: None,
        })
        .expect("enqueue SendMessage");

    // Optimistic local message.
    let optimistic = wait_for(&engine, &mut pending, TIMEOUT, |event| {
        matches!(event, Event::MessagesAppended { messages, .. } if messages.iter().any(|m| m.spans.iter().any(|s| s.text == "hello echo")))
    })
    .expect("optimistic message should be emitted");
    match optimistic {
        Event::MessagesAppended {
            messages,
            unread_delta,
            mention_delta,
            ..
        } => {
            assert_eq!(messages.len(), 1);
            assert_eq!(messages[0].sender, "alice");
            assert_eq!(messages[0].kind, irc_core::coalesce::MessageKind::Chat);
            assert_eq!(unread_delta, 0);
            assert_eq!(mention_delta, 0);
        }
        other => panic!("unexpected event: {other:?}"),
    }

    // The server echoes our PRIVMSG and then sends a marker. The echo must be
    // dropped by `consume_matching_echo`, so only the marker is appended.
    let marker = wait_for(&engine, &mut pending, TIMEOUT, |event| {
        matches!(event, Event::MessagesAppended { messages, .. } if messages.iter().any(|m| m.spans.iter().any(|s| s.text == "marker-after-echo")))
    })
    .expect("marker after echo should arrive");
    match marker {
        Event::MessagesAppended { messages, .. } => {
            assert_eq!(messages.len(), 1);
            assert!(
                messages[0]
                    .spans
                    .iter()
                    .all(|span| span.text != "hello echo"),
                "echo must not duplicate the optimistic message"
            );
        }
        other => panic!("unexpected event: {other:?}"),
    }

    assert!(
        wait_for_condition(Duration::from_secs(1), || {
            server
                .recorded_commands()
                .iter()
                .any(|line| line == "PRIVMSG #echo :hello echo")
        }),
        "PRIVMSG should reach the server"
    );

    engine.shutdown();
    server.shutdown();
}

#[test]
fn engine_formatted_message_spans_time_and_avatar() {
    let line = "@time=2026-12-19T18:00:00.000Z;msgid=fmt-1 :bob!b@mock PRIVMSG #fmt :\u{0003}04red\u{000f} https://example.org/x @alice";
    let second = "@time=2026-12-19T18:00:10.000Z;msgid=fmt-2 :bob!b@mock PRIVMSG #fmt :second line";
    let server = ScriptServer::spawn(ScriptConfig {
        post_join_lines: vec![line.to_owned(), second.to_owned()],
        ..ScriptConfig::default()
    })
    .expect("spawn script server");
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
            name: "#fmt".to_owned(),
            key: None,
        })
        .expect("enqueue JoinChannel");

    let mut collected: Vec<ChatMessageView> = Vec::new();
    let deadline = Instant::now() + TIMEOUT;
    while collected.len() < 2 {
        let remaining = deadline
            .checked_duration_since(Instant::now())
            .expect("formatted messages should arrive");
        match next_event(&engine, &mut pending, remaining) {
            Some(Event::MessagesAppended { messages, .. }) => collected.extend(messages),
            Some(_) => {}
            None => panic!("timed out waiting for formatted messages: {collected:?}"),
        }
    }
    let first = collected
        .iter()
        .find(|m| m.server_msgid.as_deref() == Some("fmt-1"))
        .expect("fmt-1");
    assert_eq!(first.timestamp_ms, 1_797_703_200_000);
    assert_eq!(first.sender, "bob");
    assert_eq!(first.sender_key.as_str(), "bob");
    assert_eq!(first.reply_to, None);
    assert!(first.spans.iter().any(
        |s| s.kind == irc_core::irc_format::SpanKind::Url && s.text == "https://example.org/x"
    ));
    assert!(first.spans.iter().any(|s| s.style.fg.is_some()));
    assert!(
        first
            .spans
            .iter()
            .any(|s| s.kind == irc_core::irc_format::SpanKind::Mention)
    );
    assert!(
        first
            .avatar_data_uri
            .as_deref()
            .is_some_and(|uri| uri.starts_with("data:image/svg+xml;utf8,"))
    );
    let color = first.nick_color_hex.as_deref().expect("nick color");
    assert!(color.starts_with('#') && color.len() == 7);

    let second_view = collected
        .iter()
        .find(|m| m.server_msgid.as_deref() == Some("fmt-2"))
        .expect("fmt-2");
    assert_eq!(second_view.timestamp_ms, 1_797_703_210_000);
    assert!(second_view.coalesced);

    engine.shutdown();
    server.shutdown();
}

#[test]
fn engine_message_anatomy_prefix_action_and_theme_refresh() {
    let lines = vec![
        "@time=2026-12-19T18:00:00.000Z;msgid=anat-1 :bob!b@mock PRIVMSG #anat :hello"
            .to_owned(),
        "@time=2026-12-19T18:00:05.000Z;msgid=anat-2 :bob!b@mock PRIVMSG #anat :\u{0001}ACTION waves\u{0001}"
            .to_owned(),
        "@time=2026-12-19T18:00:10.000Z;msgid=anat-3 :carol!c@mock PRIVMSG #anat :second"
            .to_owned(),
        "@time=2026-12-19T18:00:20.000Z;msgid=anat-4 :carol!c@mock PRIVMSG #anat :third"
            .to_owned(),
    ];
    let server = ScriptServer::spawn(ScriptConfig {
        names: vec!["@bob".to_owned(), "+carol".to_owned()],
        post_join_lines: lines,
        ..ScriptConfig::default()
    })
    .expect("spawn script server");
    let engine = Engine::spawn(
        EngineConfig::default(),
        vec![server_config(6, server.addr().port(), "alice")],
    )
    .expect("spawn engine");
    let mut pending = VecDeque::new();
    wait_registered_nick(&engine, ServerId(6), "alice", &mut pending);
    engine
        .try_send(Command::JoinChannel {
            server_id: ServerId(6),
            name: "#anat".to_owned(),
            key: None,
        })
        .expect("enqueue JoinChannel");

    let channel_id = wait_for_channel_named(&engine, ServerId(6), "#anat", &mut pending);
    let mut collected: Vec<ChatMessageView> = Vec::new();
    let deadline = Instant::now() + TIMEOUT;
    while collected.len() < 4 {
        let remaining = deadline
            .checked_duration_since(Instant::now())
            .expect("anatomy messages should arrive");
        match next_event(&engine, &mut pending, remaining) {
            Some(Event::MessagesAppended {
                channel_id: id,
                messages,
                ..
            }) if id == channel_id => collected.extend(messages),
            Some(_) => {}
            None => panic!("timed out waiting for anatomy messages: {collected:?}"),
        }
    }

    let first = collected
        .iter()
        .find(|m| m.server_msgid.as_deref() == Some("anat-1"))
        .expect("anat-1");
    assert_eq!(first.sender_prefix, Some('@'));
    assert_eq!(first.kind, MessageKind::Chat);
    assert!(!first.coalesced);
    let dark_color = first.nick_color_hex.clone().expect("dark nick color");
    let dark_avatar = first.avatar_data_uri.clone().expect("dark avatar");

    let action = collected
        .iter()
        .find(|m| m.server_msgid.as_deref() == Some("anat-2"))
        .expect("anat-2");
    assert_eq!(action.kind, MessageKind::Action);
    assert!(!action.coalesced, "action must not coalesce with chat");
    assert_eq!(action.sender_prefix, Some('@'));

    let second = collected
        .iter()
        .find(|m| m.server_msgid.as_deref() == Some("anat-3"))
        .expect("anat-3");
    let third = collected
        .iter()
        .find(|m| m.server_msgid.as_deref() == Some("anat-4"))
        .expect("anat-4");
    assert_eq!(second.sender_prefix, Some('+'));
    assert!(!second.coalesced);
    assert!(
        third.coalesced,
        "consecutive chat from same sender coalesces"
    );

    engine
        .try_send(Command::UpdateConfig {
            patch: Box::new(ConfigPatch {
                appearance: Some(AppearancePatch {
                    theme: Some("light".to_owned()),
                    ..AppearancePatch::default()
                }),
                ..ConfigPatch::default()
            }),
        })
        .expect("enqueue theme UpdateConfig");
    wait_for(
        &engine,
        &mut pending,
        TIMEOUT,
        |event| matches!(event, Event::ConfigUpdated { revision } if *revision == 1),
    )
    .expect("theme update should emit ConfigUpdated");

    engine
        .try_send(Command::RequestHistoryWindow {
            server_id: ServerId(6),
            channel_id,
            anchor: None,
            limit: 10,
        })
        .expect("enqueue RequestHistoryWindow");
    let window = wait_for(&engine, &mut pending, TIMEOUT, |event| {
        matches!(event, Event::HistoryWindowLoaded { channel_id: id, .. } if *id == channel_id)
    })
    .expect("history window should arrive");
    match window {
        Event::HistoryWindowLoaded { messages, .. } => {
            let refreshed = messages
                .iter()
                .find(|m| m.server_msgid.as_deref() == Some("anat-1"))
                .expect("anat-1 in history");
            assert_eq!(refreshed.sender_prefix, Some('@'));
            assert_ne!(
                refreshed.nick_color_hex.as_deref(),
                Some(dark_color.as_str()),
                "theme refresh should recompute nick color"
            );
            assert_ne!(
                refreshed.avatar_data_uri.as_deref(),
                Some(dark_avatar.as_str()),
                "theme refresh should recompute avatar"
            );
        }
        other => panic!("unexpected event: {other:?}"),
    }

    engine.shutdown();
    server.shutdown();
}

#[test]
fn engine_slash_commands_help_and_unknown_command() {
    let server = MockIrcServer::spawn().expect("spawn mock server");
    let engine = Engine::spawn(
        EngineConfig::default(),
        vec![server_config(5, server.addr().port(), "alice")],
    )
    .expect("spawn engine");
    let mut pending = VecDeque::new();
    wait_registered_nick(&engine, ServerId(5), "alice", &mut pending);

    engine
        .try_send(Command::JoinChannel {
            server_id: ServerId(5),
            name: "#commands".to_owned(),
            key: None,
        })
        .expect("enqueue JoinChannel");
    let channel_id = wait_for_channel_named(&engine, ServerId(5), "#commands", &mut pending);

    engine
        .try_send(Command::ExecuteSlashCommand {
            server_id: ServerId(5),
            channel_id: Some(channel_id),
            raw_input: "/me waves".to_owned(),
        })
        .expect("enqueue /me");
    let action_event = wait_for(&engine, &mut pending, TIMEOUT, |event| {
        matches!(
            event,
            Event::MessagesAppended { messages, .. }
                if messages.iter().any(|m| m.kind == irc_core::coalesce::MessageKind::Action)
        )
    })
    .expect("/me should emit an optimistic Action message");
    match action_event {
        Event::MessagesAppended { messages, .. } => {
            assert!(messages[0].spans.iter().any(|s| s.text == "waves"));
        }
        other => panic!("unexpected event: {other:?}"),
    }

    for (raw_input, expected_line) in [
        ("/topic hello world", "TOPIC #commands :hello world"),
        ("/join #second secret", "JOIN #second secret"),
        ("/nick newnick", "NICK newnick"),
        ("/away lunch", "AWAY :lunch"),
        ("/back", "AWAY"),
        ("/whois bob", "WHOIS bob"),
        ("/kick bob spam", "KICK #commands bob :spam"),
        ("/mode #commands +m", "MODE #commands +m"),
    ] {
        engine
            .try_send(Command::ExecuteSlashCommand {
                server_id: ServerId(5),
                channel_id: Some(channel_id),
                raw_input: raw_input.to_owned(),
            })
            .expect("enqueue slash command");
        assert!(
            wait_for_condition(Duration::from_secs(6), || {
                server
                    .recorded_commands()
                    .iter()
                    .any(|line| line == expected_line)
            }),
            "missing recorded line {expected_line:?} for {raw_input}"
        );
    }

    engine
        .try_send(Command::ExecuteSlashCommand {
            server_id: ServerId(5),
            channel_id: Some(channel_id),
            raw_input: "/help".to_owned(),
        })
        .expect("enqueue /help");
    let help = wait_for(
        &engine,
        &mut pending,
        TIMEOUT,
        |event| matches!(event, Event::UserFriendlyNotice { title, .. } if title == "Help"),
    )
    .expect("/help should emit a notice");
    match help {
        Event::UserFriendlyNotice { body, severity, .. } => {
            assert_eq!(severity, NoticeSeverity::Info);
            assert!(body.contains("/join"));
            assert!(body.contains("/clear"));
        }
        other => panic!("unexpected event: {other:?}"),
    }

    engine
        .try_send(Command::ExecuteSlashCommand {
            server_id: ServerId(5),
            channel_id: Some(channel_id),
            raw_input: "/bogus".to_owned(),
        })
        .expect("enqueue /bogus");
    let unknown = wait_for(&engine, &mut pending, TIMEOUT, |event| {
        matches!(event, Event::UserFriendlyNotice { title, .. } if title == "Slash command error")
    })
    .expect("unknown command should emit a notice");
    match unknown {
        Event::UserFriendlyNotice { body, severity, .. } => {
            assert_eq!(severity, NoticeSeverity::Warning);
            assert!(body.contains("/bogus"));
            assert!(body.contains("/help"));
        }
        other => panic!("unexpected event: {other:?}"),
    }

    // `/me` on the wire uses CTCP ACTION framing.
    assert!(
        wait_for_condition(Duration::from_secs(2), || {
            server
                .recorded_commands()
                .iter()
                .any(|line| line == "PRIVMSG #commands :\u{0001}ACTION waves\u{0001}")
        }),
        "missing CTCP ACTION PRIVMSG: {:?}",
        server.recorded_commands()
    );

    engine.shutdown();
    server.shutdown();
}

#[test]
fn engine_mark_read_resets_unread_and_channel_list() {
    let server = MockIrcServer::spawn_with(MockConfig {
        scenario: FaultScenario::BurstOnJoin {
            count: 5,
            batched: false,
        },
        ..MockConfig::default()
    })
    .expect("spawn mock server");
    let engine = Engine::spawn(
        EngineConfig::default(),
        vec![server_config(6, server.addr().port(), "alice")],
    )
    .expect("spawn engine");
    let mut pending = VecDeque::new();
    wait_registered_nick(&engine, ServerId(6), "alice", &mut pending);

    // Join #other first so it becomes the active buffer.
    engine
        .try_send(Command::JoinChannel {
            server_id: ServerId(6),
            name: "#other".to_owned(),
            key: None,
        })
        .expect("join #other");
    let other_id = wait_for_channel_named(&engine, ServerId(6), "#other", &mut pending);
    let mut other_messages = 0usize;
    let other_deadline = Instant::now() + TIMEOUT;
    while other_messages < 5 {
        let remaining = other_deadline
            .checked_duration_since(Instant::now())
            .expect("burst on #other");
        match next_event(&engine, &mut pending, remaining) {
            Some(Event::MessagesAppended {
                channel_id,
                messages,
                unread_delta,
                ..
            }) if channel_id == other_id => {
                assert_eq!(unread_delta, 0, "#other is the active buffer");
                other_messages += messages.len();
            }
            Some(_) => {}
            None => panic!("timed out waiting for #other burst"),
        }
    }

    // Join #target while #other stays active -> unread increments.
    engine
        .try_send(Command::JoinChannel {
            server_id: ServerId(6),
            name: "#target".to_owned(),
            key: None,
        })
        .expect("join #target");
    let channel_id = wait_for_channel_named(&engine, ServerId(6), "#target", &mut pending);
    assert_ne!(channel_id, other_id);
    let mut target_messages = 0usize;
    let mut last_id: Option<MsgId> = None;
    let deadline = Instant::now() + TIMEOUT;
    while target_messages < 5 {
        let remaining = deadline
            .checked_duration_since(Instant::now())
            .expect("burst on #target");
        match next_event(&engine, &mut pending, remaining) {
            Some(Event::MessagesAppended {
                channel_id: message_channel,
                messages,
                unread_delta,
                ..
            }) if message_channel == channel_id => {
                assert_eq!(unread_delta, 1);
                target_messages += messages.len();
                last_id = messages.last().map(|m| m.id);
            }
            Some(_) => {}
            None => panic!("timed out waiting for #target burst ({target_messages}/5)"),
        }
    }

    engine
        .try_send(Command::MarkRead {
            server_id: ServerId(6),
            channel_id,
            up_to: last_id.expect("last message id"),
        })
        .expect("enqueue MarkRead");
    let updated = wait_for(&engine, &mut pending, TIMEOUT, |event| {
        matches!(
            event,
            Event::ChannelListUpdated { server_id: id, channels }
                if *id == ServerId(6)
                    && channels.iter().any(|c| c.id == channel_id && c.unread_count == 0)
                    && channels.iter().any(|c| c.name == "#target")
        )
    });
    assert!(
        updated.is_some(),
        "MarkRead should emit ChannelListUpdated with zero unread"
    );

    engine.shutdown();
    server.shutdown();
}

#[test]
fn engine_typing_and_reaction_updates() {
    let server = ScriptServer::spawn(ScriptConfig {
        post_join_lines: vec![
            "@+typing=active :bob!b@mock TAGMSG #typing".to_owned(),
            "@+draft/react=👍;+draft/reply=msg-1 :bob!b@mock TAGMSG #typing".to_owned(),
        ],
        ..ScriptConfig::default()
    })
    .expect("spawn script server");
    let engine = Engine::spawn(
        EngineConfig::default(),
        vec![server_config(7, server.addr().port(), "alice")],
    )
    .expect("spawn engine");
    let mut pending = VecDeque::new();
    wait_registered_nick(&engine, ServerId(7), "alice", &mut pending);
    engine
        .try_send(Command::JoinChannel {
            server_id: ServerId(7),
            name: "#typing".to_owned(),
            key: None,
        })
        .expect("join #typing");

    let typing = wait_for(&engine, &mut pending, TIMEOUT, |event| {
        matches!(event, Event::TypingUpdated { active_typers, .. } if active_typers.iter().any(|n| n == "bob"))
    })
    .expect("TypingUpdated should list bob");
    let channel_id = match typing {
        Event::TypingUpdated { channel_id, .. } => channel_id,
        other => panic!("unexpected event: {other:?}"),
    };
    let reaction = wait_for(&engine, &mut pending, TIMEOUT, |event| {
        matches!(
            event,
            Event::ReactionUpdated {
                target_msgid,
                emoji,
                count,
                reacted_by_me,
                ..
            } if target_msgid == "msg-1" && emoji == "👍" && *count == 1 && !*reacted_by_me
        )
    });
    assert!(
        reaction.is_some(),
        "incoming reaction should emit ReactionUpdated"
    );

    engine
        .try_send(Command::SendTyping {
            server_id: ServerId(7),
            channel_id,
            state: TypingState::Active,
        })
        .expect("enqueue SendTyping");
    assert!(
        wait_for_condition(Duration::from_secs(2), || {
            server
                .recorded_commands()
                .iter()
                .any(|line| line == "@+typing=active TAGMSG #typing")
        }),
        "missing typing TAGMSG: {:?}",
        server.recorded_commands()
    );

    engine
        .try_send(Command::SendReaction {
            server_id: ServerId(7),
            channel_id,
            target_msgid: "msg-1".to_owned(),
            emoji: "🎉".to_owned(),
        })
        .expect("enqueue SendReaction");
    let own_reaction = wait_for(&engine, &mut pending, TIMEOUT, |event| {
        matches!(
            event,
            Event::ReactionUpdated {
                target_msgid,
                emoji,
                count,
                reacted_by_me,
                ..
            } if target_msgid == "msg-1" && emoji == "🎉" && *count == 1 && *reacted_by_me
        )
    });
    assert!(
        own_reaction.is_some(),
        "own reaction should emit ReactionUpdated"
    );
    assert!(
        wait_for_condition(Duration::from_secs(2), || {
            server
                .recorded_commands()
                .iter()
                .any(|line| line == "@+draft/react=🎉;+draft/reply=msg-1 TAGMSG #typing")
        }),
        "missing reaction TAGMSG: {:?}",
        server.recorded_commands()
    );

    // Toggle off again.
    engine
        .try_send(Command::SendReaction {
            server_id: ServerId(7),
            channel_id,
            target_msgid: "msg-1".to_owned(),
            emoji: "🎉".to_owned(),
        })
        .expect("enqueue toggle off");
    let toggled = wait_for(&engine, &mut pending, TIMEOUT, |event| {
        matches!(
            event,
            Event::ReactionUpdated {
                emoji,
                count,
                reacted_by_me,
                ..
            } if emoji == "🎉" && *count == 0 && !*reacted_by_me
        )
    });
    assert!(toggled.is_some(), "second reaction should toggle off");

    engine.shutdown();
    server.shutdown();
}

#[test]
fn engine_typing_expires_after_ttl() {
    let server = ScriptServer::spawn(ScriptConfig {
        post_join_lines: vec!["@+typing=active :bob!b@mock TAGMSG #ttl".to_owned()],
        ..ScriptConfig::default()
    })
    .expect("spawn script server");
    let engine = Engine::spawn(
        EngineConfig::default(),
        vec![server_config(8, server.addr().port(), "alice")],
    )
    .expect("spawn engine");
    let mut pending = VecDeque::new();
    wait_registered_nick(&engine, ServerId(8), "alice", &mut pending);
    engine
        .try_send(Command::JoinChannel {
            server_id: ServerId(8),
            name: "#ttl".to_owned(),
            key: None,
        })
        .expect("join #ttl");

    wait_for(&engine, &mut pending, TIMEOUT, |event| {
        matches!(event, Event::TypingUpdated { active_typers, .. } if !active_typers.is_empty())
    })
    .expect("bob starts typing");
    let expired = wait_for(
        &engine,
        &mut pending,
        Duration::from_secs(9),
        |event| matches!(event, Event::TypingUpdated { active_typers, .. } if active_typers.is_empty()),
    );
    assert!(
        expired.is_some(),
        "typing indicator should expire after TTL"
    );

    engine.shutdown();
    server.shutdown();
}

#[test]
fn engine_split_long_message_preserves_utf8_and_zwj_clusters() {
    let server = ScriptServer::spawn(ScriptConfig {
        linelen: 512,
        post_join_lines: vec![":bot!b@mock PRIVMSG #split :ready".to_owned()],
        ..ScriptConfig::default()
    })
    .expect("spawn script server");
    let engine = Engine::spawn(
        EngineConfig::default(),
        vec![server_config(9, server.addr().port(), "alice")],
    )
    .expect("spawn engine");
    let mut pending = VecDeque::new();
    wait_registered_nick(&engine, ServerId(9), "alice", &mut pending);
    engine
        .try_send(Command::JoinChannel {
            server_id: ServerId(9),
            name: "#split".to_owned(),
            key: None,
        })
        .expect("join #split");
    let ready = wait_for(&engine, &mut pending, TIMEOUT, |event| {
        matches!(event, Event::MessagesAppended { messages, .. } if messages.iter().any(|m| m.spans.iter().any(|s| s.text == "ready")))
    })
    .expect("ready marker should arrive (LINELEN applied)");
    let channel_id = match ready {
        Event::MessagesAppended { channel_id, .. } => channel_id,
        other => panic!("unexpected event: {other:?}"),
    };

    let family = "👨‍👩‍👧‍👦";
    let long_text = format!("a{}", family.repeat(40)); // > 512 bytes
    engine
        .try_send(Command::SendMessage {
            server_id: ServerId(9),
            channel_id,
            text: long_text.clone(),
            reply_to: None,
        })
        .expect("enqueue long message");
    let collect_chunks = |server: &ScriptServer| -> Vec<String> {
        server
            .recorded_commands()
            .iter()
            .filter_map(|line| {
                line.strip_prefix("PRIVMSG #split :")
                    .filter(|rest| *rest != "ready")
                    .map(str::to_owned)
            })
            .collect()
    };
    assert!(
        wait_for_condition(Duration::from_secs(4), || {
            collect_chunks(&server).concat() == long_text
        }),
        "long message should split into multiple PRIVMSGs: {:?}",
        server.recorded_commands()
    );
    let recorded = server.recorded_commands();
    let mut chunks: Vec<String> = Vec::new();
    for line in &recorded {
        if let Some(rest) = line.strip_prefix("PRIVMSG #split :") {
            if rest == "ready" {
                continue;
            }
            assert!(
                line.len() <= 512,
                "line exceeds LINELEN: {} bytes",
                line.len()
            );
            assert!(
                !rest.ends_with('\u{200D}') && !rest.starts_with('\u{200D}'),
                "ZWJ cluster was split at chunk boundary: {rest:?}"
            );
            assert!(!rest.contains('\u{FFFD}'));
            chunks.push(rest.to_owned());
        }
    }
    assert!(chunks.len() >= 2, "expected split chunks, got {chunks:?}");
    assert_eq!(
        chunks.concat(),
        long_text,
        "chunks must round-trip exactly without cutting chars"
    );

    // Multi-line input becomes separate PRIVMSG commands.
    engine
        .try_send(Command::SendMessage {
            server_id: ServerId(9),
            channel_id,
            text: "line one\nline two".to_owned(),
            reply_to: None,
        })
        .expect("enqueue multiline message");
    assert!(
        wait_for_condition(Duration::from_secs(3), || {
            let recorded = server.recorded_commands();
            recorded.iter().any(|l| l == "PRIVMSG #split :line one")
                && recorded.iter().any(|l| l == "PRIVMSG #split :line two")
        }),
        "multiline message should send one PRIVMSG per line"
    );

    // CRLF injection must be rejected without sending QUIT.
    engine
        .try_send(Command::SendMessage {
            server_id: ServerId(9),
            channel_id,
            text: "bad\r\nQUIT :owned".to_owned(),
            reply_to: None,
        })
        .expect("enqueue injected text");
    wait_for(&engine, &mut pending, TIMEOUT, |event| {
        matches!(event, Event::UserFriendlyNotice { title, .. } if title == "Message rejected")
    })
    .expect("control characters should be rejected with a notice");
    assert!(
        !server
            .recorded_commands()
            .iter()
            .any(|line| line.contains("QUIT :owned")),
        "CRLF injection must not reach the wire"
    );

    // Oversized formatted input is rejected with a notice, never a panic.
    engine
        .try_send(Command::SendMessage {
            server_id: ServerId(9),
            channel_id,
            text: "a".repeat(MAX_FORMAT_INPUT_LEN + 1),
            reply_to: None,
        })
        .expect("enqueue oversized message");
    wait_for(&engine, &mut pending, TIMEOUT, |event| {
        matches!(event, Event::UserFriendlyNotice { title, .. } if title == "Message is too long")
    })
    .expect("oversized input should be rejected with a notice");

    engine.shutdown();
    server.shutdown();
}

fn update_long_message_mode(engine: &Engine, mode: &str) {
    engine
        .try_send(Command::UpdateConfig {
            patch: Box::new(ConfigPatch {
                messages: Some(MessagesPatch {
                    long_message_mode: Some(mode.to_owned()),
                    ..MessagesPatch::default()
                }),
                ..ConfigPatch::default()
            }),
        })
        .expect("enqueue UpdateConfig");
}

#[test]
fn engine_long_message_mode_block_and_split_notice() {
    let server = ScriptServer::spawn(ScriptConfig {
        linelen: 512,
        caps: "multi-prefix message-tags server-time".to_owned(),
        post_join_lines: vec![":bot!b@mock PRIVMSG #split :ready".to_owned()],
        ..ScriptConfig::default()
    })
    .expect("spawn script server");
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
            name: "#split".to_owned(),
            key: None,
        })
        .expect("join #split");
    let ready = wait_for(&engine, &mut pending, TIMEOUT, |event| {
        matches!(event, Event::MessagesAppended { messages, .. } if messages.iter().any(|m| m.spans.iter().any(|s| s.text == "ready")))
    })
    .expect("ready marker should arrive");
    let channel_id = match ready {
        Event::MessagesAppended { channel_id, .. } => channel_id,
        other => panic!("unexpected event: {other:?}"),
    };

    update_long_message_mode(&engine, "block");
    wait_for(&engine, &mut pending, TIMEOUT, |event| {
        matches!(event, Event::ConfigUpdated { revision: 1 })
    })
    .expect("block mode config should apply");

    let too_long = "x".repeat(500);
    engine
        .try_send(Command::SendMessage {
            server_id: ServerId(11),
            channel_id,
            text: too_long.clone(),
            reply_to: None,
        })
        .expect("enqueue blocked message");
    wait_for(&engine, &mut pending, TIMEOUT, |event| {
        matches!(
            event,
            Event::UserFriendlyNotice {
                severity: NoticeSeverity::Warning,
                title,
                body,
                ..
            } if title == "Message is too long" && body.contains("byte limit")
        )
    })
    .expect("block mode should emit a warning notice");

    // A short message ordered after the blocked one still reaches the wire;
    // the rejected payload must never appear in the recorded commands.
    engine
        .try_send(Command::SendMessage {
            server_id: ServerId(11),
            channel_id,
            text: "ok".to_owned(),
            reply_to: None,
        })
        .expect("enqueue short message");
    assert!(
        wait_for_condition(Duration::from_secs(3), || {
            server
                .recorded_commands()
                .iter()
                .any(|line| line == "PRIVMSG #split :ok")
        }),
        "short message should be sent after blocked message"
    );
    assert!(
        !server
            .recorded_commands()
            .iter()
            .any(|line| line.contains(&too_long)),
        "block mode must not put oversized payload on the wire"
    );

    update_long_message_mode(&engine, "auto-split");
    wait_for(&engine, &mut pending, TIMEOUT, |event| {
        matches!(event, Event::ConfigUpdated { revision: 2 })
    })
    .expect("auto-split mode config should apply");

    let split_text = "ą".repeat(300); // 600 bytes -> two chunks under 512 LINELEN
    engine
        .try_send(Command::SendMessage {
            server_id: ServerId(11),
            channel_id,
            text: split_text.clone(),
            reply_to: None,
        })
        .expect("enqueue split message");
    let appended = wait_for(&engine, &mut pending, TIMEOUT, |event| {
        matches!(
            event,
            Event::MessagesAppended { messages, .. }
                if messages.iter().any(|m| m.spans.iter().any(|s| s.text.contains('ą')))
        )
    })
    .expect("split parts should be appended for the timeline");
    if let Event::MessagesAppended { messages, .. } = appended {
        assert!(
            messages.len() >= 2,
            "expected one view per split part, got {messages:?}"
        );
        assert!(
            messages
                .iter()
                .all(|view| view.delivery == Some(DeliveryState::Sent)),
            "split parts without echo-message should be marked Sent: {messages:?}"
        );
    }
    wait_for(&engine, &mut pending, TIMEOUT, |event| {
        matches!(
            event,
            Event::UserFriendlyNotice {
                severity: NoticeSeverity::Info,
                title,
                ..
            } if title == "Message split"
        )
    })
    .expect("auto-split should emit an info notice");
    assert!(
        wait_for_condition(Duration::from_secs(4), || {
            let chunks: Vec<String> = server
                .recorded_commands()
                .iter()
                .filter_map(|line| {
                    line.strip_prefix("PRIVMSG #split :")
                        .filter(|rest| *rest != "ready" && *rest != "ok")
                        .map(str::to_owned)
                })
                .collect();
            !chunks.is_empty() && chunks.concat() == split_text
        }),
        "split chunks must round-trip the UTF-8 payload: {:?}",
        server.recorded_commands()
    );
    let chunks: Vec<String> = server
        .recorded_commands()
        .iter()
        .filter_map(|line| {
            line.strip_prefix("PRIVMSG #split :")
                .filter(|rest| *rest != "ready" && *rest != "ok")
                .map(str::to_owned)
        })
        .collect();
    assert!(chunks.len() >= 2, "expected multiple chunks: {chunks:?}");
    for line in server.recorded_commands() {
        if line.starts_with("PRIVMSG #split :") {
            assert!(line.len() <= 512, "line exceeds LINELEN: {line:?}");
        }
    }

    engine.shutdown();
    server.shutdown();
}

#[test]
fn engine_names_5000_members_and_topic_spans() {
    let mut names: Vec<String> = (0..5_000)
        .map(|i| {
            if i == 0 {
                "@op0".to_owned()
            } else if i == 1 {
                "+voice1".to_owned()
            } else {
                format!("user{i}")
            }
        })
        .collect();
    names[0] = "@op0".to_owned();
    let server = ScriptServer::spawn(ScriptConfig {
        names,
        post_join_lines: vec![
            ":bob!b@mock TOPIC #big :hello \u{0002}bold\u{000f} topic".to_owned(),
        ],
        ..ScriptConfig::default()
    })
    .expect("spawn script server");
    let engine = Engine::spawn(
        EngineConfig::default(),
        vec![server_config(10, server.addr().port(), "alice")],
    )
    .expect("spawn engine");
    let mut pending = VecDeque::new();
    wait_registered_nick(&engine, ServerId(10), "alice", &mut pending);
    engine
        .try_send(Command::JoinChannel {
            server_id: ServerId(10),
            name: "#big".to_owned(),
            key: None,
        })
        .expect("join #big");

    let delta = wait_for(
        &engine,
        &mut pending,
        TIMEOUT,
        |event| matches!(event, Event::MembersDelta { added, .. } if added.len() >= 5_000),
    )
    .expect("5000-member NAMES should emit one MembersDelta");
    match delta {
        Event::MembersDelta { added, .. } => {
            assert_eq!(added.len(), 5_000);
            let op = added.iter().find(|m| m.nick == "op0").expect("op0 present");
            assert_eq!(op.highest_prefix, Some('@'));
            let voice = added
                .iter()
                .find(|m| m.nick == "voice1")
                .expect("voice1 present");
            assert_eq!(voice.highest_prefix, Some('+'));
        }
        other => panic!("unexpected event: {other:?}"),
    }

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
            assert_eq!(set_by.as_deref(), Some("bob"));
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
