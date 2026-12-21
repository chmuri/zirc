//! Deterministic offline tests for the per-network server status buffer
//! (MOTD, numerics, server notices, errors, reconnect/backoff, and part
//! protection) using loopback `127.0.0.1:0` servers only.

#![forbid(unsafe_code)]
#![allow(clippy::expect_used)]

use std::collections::VecDeque;
use std::io::{self, BufRead, BufReader, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use irc_client::transport::TlsMode;
use irc_client::{Engine, EngineConfig, EngineServerConfig};
use irc_core::coalesce::MessageKind;
use irc_core::{
    ChannelId, ChannelSummary, ChatMessageView, Command, ConnectionState, DisconnectReason, Event,
    NoticeSeverity, ServerId,
};
use irc_testkit::{FaultScenario, MockConfig, MockIrcServer};

const TIMEOUT: Duration = Duration::from_secs(5);
const STATUS_NAME: &str = "Status";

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

fn wait_for_status_channel(
    engine: &Engine,
    pending: &mut VecDeque<Event>,
    server_id: ServerId,
) -> ChannelSummary {
    let event = wait_for(engine, pending, TIMEOUT, |event| {
        matches!(
            event,
            Event::ChannelListUpdated { server_id: id, channels }
                if *id == server_id && channels.iter().any(|c| c.name == STATUS_NAME)
        )
    })
    .expect("ChannelListUpdated should include the server status buffer");
    match event {
        Event::ChannelListUpdated { channels, .. } => channels
            .into_iter()
            .find(|channel| channel.name == STATUS_NAME)
            .expect("status channel summary"),
        other => panic!("unexpected event: {other:?}"),
    }
}

fn message_text(message: &ChatMessageView) -> String {
    message
        .spans
        .iter()
        .map(|span| span.text.as_str())
        .collect::<Vec<_>>()
        .join("")
}

fn wait_for_status_message(
    engine: &Engine,
    pending: &mut VecDeque<Event>,
    status_id: ChannelId,
    needle: &str,
) -> ChatMessageView {
    let event = wait_for(engine, pending, TIMEOUT, |event| {
        matches!(
            event,
            Event::MessagesAppended { channel_id, messages, .. }
                if *channel_id == status_id
                    && messages.iter().any(|message| {
                        message.kind == MessageKind::System
                            && message_text(message).contains(needle)
                    })
        )
    })
    .unwrap_or_else(|| panic!("timed out waiting for status message containing {needle:?}"));
    match event {
        Event::MessagesAppended { messages, .. } => messages
            .into_iter()
            .find(|message| message_text(message).contains(needle))
            .expect("matching status message"),
        other => panic!("unexpected event: {other:?}"),
    }
}

fn wait_for_registered(engine: &Engine, pending: &mut VecDeque<Event>, server_id: ServerId) {
    wait_for(engine, pending, TIMEOUT, |event| {
        matches!(
            event,
            Event::ServerStateChanged {
                server_id: id,
                state: ConnectionState::Registered { .. },
            } if *id == server_id
        )
    })
    .expect("engine should reach Registered");
}

#[test]
fn status_buffer_receives_welcome_and_isupport_after_connect() {
    let server = MockIrcServer::spawn().expect("spawn mock server");
    let config = server_config(1, server.addr().port(), "alice");
    let engine = Engine::spawn(EngineConfig::default(), vec![config])
        .expect("engine coordinator should spawn");
    let mut pending = VecDeque::new();

    engine
        .try_send(Command::ConnectServer {
            server_id: ServerId(1),
        })
        .expect("enqueue ConnectServer");

    let status = wait_for_status_channel(&engine, &mut pending, ServerId(1));
    assert_eq!(status.name, STATUS_NAME);
    assert!(!status.is_direct, "status entry must not be a DM");
    assert!(!status.is_favorite);
    assert_eq!(status.mention_count, 0);
    let status_id = status.id;

    let welcome = wait_for_status_message(&engine, &mut pending, status_id, "Welcome");
    assert_eq!(welcome.kind, MessageKind::System);
    assert_eq!(welcome.sender, "Status");

    let features = wait_for_status_message(&engine, &mut pending, status_id, "Server features");
    assert_eq!(features.kind, MessageKind::System);
    assert!(message_text(&features).contains("CHANTYPES=#"));

    wait_for_registered(&engine, &mut pending, ServerId(1));

    engine.shutdown();
    server.shutdown();
}

#[test]
fn status_buffer_reports_sasl_failure_alongside_user_notice() {
    let server = MockIrcServer::spawn_with(MockConfig {
        scenario: FaultScenario::SaslFail,
        ..MockConfig::default()
    })
    .expect("spawn mock server with SaslFail");
    let config = server_config(2, server.addr().port(), "alice").with_sasl("alice", "wrong");
    let engine = Engine::spawn(EngineConfig::default(), vec![config])
        .expect("engine coordinator should spawn");
    let mut pending = VecDeque::new();

    engine
        .try_send(Command::ConnectServer {
            server_id: ServerId(2),
        })
        .expect("enqueue ConnectServer");

    let status = wait_for_status_channel(&engine, &mut pending, ServerId(2));
    wait_for(&engine, &mut pending, TIMEOUT, |event| {
        matches!(
            event,
            Event::UserFriendlyNotice {
                server_id: Some(ServerId(2)),
                severity: NoticeSeverity::Error,
                ..
            }
        )
    })
    .expect("904 should emit a UserFriendlyNotice");

    let status_message = wait_for_status_message(&engine, &mut pending, status.id, "SASL");
    assert_eq!(status_message.kind, MessageKind::System);
    assert!(
        message_text(&status_message).contains("authentication failed"),
        "unexpected status text: {}",
        message_text(&status_message)
    );

    engine.shutdown();
    server.shutdown();
}

#[test]
fn status_buffer_reports_error_numeric() {
    let server = MockIrcServer::spawn_with(MockConfig {
        scenario: FaultScenario::NickInUse {
            nick: Some("alice".to_owned()),
        },
        ..MockConfig::default()
    })
    .expect("spawn mock server with NickInUse");
    let config = server_config(3, server.addr().port(), "alice");
    let engine = Engine::spawn(EngineConfig::default(), vec![config])
        .expect("engine coordinator should spawn");
    let mut pending = VecDeque::new();

    engine
        .try_send(Command::ConnectServer {
            server_id: ServerId(3),
        })
        .expect("enqueue ConnectServer");

    let status = wait_for_status_channel(&engine, &mut pending, ServerId(3));
    let status_message = wait_for_status_message(&engine, &mut pending, status.id, "433");
    assert_eq!(status_message.kind, MessageKind::System);
    assert!(
        message_text(&status_message).contains("in use"),
        "unexpected status text: {}",
        message_text(&status_message)
    );

    engine.shutdown();
    server.shutdown();
}

#[test]
fn status_buffer_reports_reconnect_backoff_with_delay() {
    let server = MockIrcServer::spawn_with(MockConfig {
        scenario: FaultScenario::IgnorePing,
        ..MockConfig::default()
    })
    .expect("spawn mock server with IgnorePing");
    let engine_config = EngineConfig {
        ping_idle_interval: Duration::from_millis(50),
        ping_timeout: Duration::from_millis(120),
        ..EngineConfig::default()
    };
    let config = server_config(4, server.addr().port(), "alice");
    let engine =
        Engine::spawn(engine_config, vec![config]).expect("engine coordinator should spawn");
    let mut pending = VecDeque::new();

    engine
        .try_send(Command::ConnectServer {
            server_id: ServerId(4),
        })
        .expect("enqueue ConnectServer");

    let status = wait_for_status_channel(&engine, &mut pending, ServerId(4));
    wait_for_registered(&engine, &mut pending, ServerId(4));

    let reconnecting = wait_for(&engine, &mut pending, TIMEOUT, |event| {
        matches!(
            event,
            Event::ServerStateChanged {
                server_id: ServerId(4),
                state: ConnectionState::Reconnecting {
                    next_retry_ms,
                    last_error: DisconnectReason::PingTimeout,
                    ..
                },
            } if *next_retry_ms > 0
        )
    })
    .expect("watchdog timeout should emit Reconnecting");
    let next_retry_ms = match reconnecting {
        Event::ServerStateChanged {
            state: ConnectionState::Reconnecting { next_retry_ms, .. },
            ..
        } => next_retry_ms,
        other => panic!("unexpected event: {other:?}"),
    };

    let expected_fragment = format!("{next_retry_ms} ms");
    let status_message = wait_for_status_message(&engine, &mut pending, status.id, "Reconnecting");
    let text = message_text(&status_message);
    assert_eq!(status_message.kind, MessageKind::System);
    assert!(
        text.contains(&expected_fragment),
        "status reconnect message should include backoff delay {expected_fragment}: {text}"
    );
    assert!(
        text.contains("Ping timeout") || text.contains("ping timeout"),
        "status reconnect message should describe the reason: {text}"
    );

    engine.shutdown();
    server.shutdown();
}

#[test]
fn status_buffer_cannot_be_parted_or_removed() {
    let server = MockIrcServer::spawn().expect("spawn mock server");
    let config = server_config(5, server.addr().port(), "alice");
    let engine = Engine::spawn(EngineConfig::default(), vec![config])
        .expect("engine coordinator should spawn");
    let mut pending = VecDeque::new();

    engine
        .try_send(Command::ConnectServer {
            server_id: ServerId(5),
        })
        .expect("enqueue ConnectServer");

    let status = wait_for_status_channel(&engine, &mut pending, ServerId(5));
    wait_for_registered(&engine, &mut pending, ServerId(5));

    engine
        .try_send(Command::PartChannel {
            server_id: ServerId(5),
            channel_id: status.id,
            reason: Some("leave".to_owned()),
        })
        .expect("enqueue PartChannel");
    wait_for(&engine, &mut pending, TIMEOUT, |event| {
        matches!(
            event,
            Event::UserFriendlyNotice { title, .. }
                if title == "Status buffer cannot be closed"
        )
    })
    .expect("parting the status buffer should be rejected with a notice");

    assert!(
        !server
            .recorded_commands()
            .iter()
            .any(|line| line.starts_with("PART")),
        "engine must never send PART for the status buffer"
    );

    engine
        .try_send(Command::SetActiveChannel {
            server_id: ServerId(5),
            channel_id: status.id,
        })
        .expect("enqueue SetActiveChannel");
    let still_present = wait_for(&engine, &mut pending, TIMEOUT, |event| {
        matches!(
            event,
            Event::ChannelListUpdated { server_id: ServerId(5), channels }
                if channels.iter().any(|channel| channel.id == status.id && channel.name == STATUS_NAME)
        )
    });
    assert!(
        still_present.is_some(),
        "status buffer should remain listed after a PartChannel command"
    );

    engine.shutdown();
    server.shutdown();
}

#[test]
fn chat_messages_never_land_in_status_buffer() {
    let server = MockIrcServer::spawn_with(MockConfig {
        scenario: FaultScenario::BurstOnJoin {
            count: 3,
            batched: false,
        },
        ..MockConfig::default()
    })
    .expect("spawn mock server with burst");
    let config = server_config(6, server.addr().port(), "alice");
    let engine = Engine::spawn(EngineConfig::default(), vec![config])
        .expect("engine coordinator should spawn");
    let mut pending = VecDeque::new();

    engine
        .try_send(Command::ConnectServer {
            server_id: ServerId(6),
        })
        .expect("enqueue ConnectServer");

    let status = wait_for_status_channel(&engine, &mut pending, ServerId(6));
    wait_for_registered(&engine, &mut pending, ServerId(6));

    engine
        .try_send(Command::JoinChannel {
            server_id: ServerId(6),
            name: "#room".to_owned(),
            key: None,
        })
        .expect("enqueue JoinChannel");
    let room_id = wait_for(&engine, &mut pending, TIMEOUT, |event| {
        matches!(
            event,
            Event::ChannelListUpdated { server_id: ServerId(6), channels }
                if channels.iter().any(|channel| channel.name == "#room")
        )
    })
    .and_then(|event| match event {
        Event::ChannelListUpdated { channels, .. } => channels
            .into_iter()
            .find(|channel| channel.name == "#room")
            .map(|channel| channel.id),
        _ => None,
    })
    .expect("room channel should be listed");

    let mut seen_status_messages: Vec<ChatMessageView> = Vec::new();
    let mut received_burst = false;
    let deadline = Instant::now() + TIMEOUT;
    while !received_burst {
        let remaining = deadline
            .checked_duration_since(Instant::now())
            .expect("timed out waiting for burst messages");
        let event = next_event(&engine, &mut pending, remaining).expect("burst event");
        if let Event::MessagesAppended {
            channel_id,
            messages,
            ..
        } = event
        {
            if channel_id == room_id
                && messages
                    .iter()
                    .any(|message| message_text(message).contains("burst message #2"))
            {
                received_burst = true;
            }
            if channel_id == status.id {
                seen_status_messages.extend(messages);
            }
        }
    }

    assert!(
        seen_status_messages
            .iter()
            .all(|message| message.kind == MessageKind::System),
        "status buffer must only ever contain system messages"
    );
    assert!(
        seen_status_messages
            .iter()
            .all(|message| !message_text(message).contains("burst message")),
        "chat messages must not be routed to the status buffer"
    );

    engine.shutdown();
    server.shutdown();
}

#[test]
fn status_buffer_receives_motd_and_server_notice() {
    let server = ScriptedStatusServer::spawn().expect("spawn scripted server");
    let config = server_config(7, server.addr().port(), "alice");
    let engine = Engine::spawn(EngineConfig::default(), vec![config])
        .expect("engine coordinator should spawn");
    let mut pending = VecDeque::new();

    engine
        .try_send(Command::ConnectServer {
            server_id: ServerId(7),
        })
        .expect("enqueue ConnectServer");

    let status = wait_for_status_channel(&engine, &mut pending, ServerId(7));

    for needle in [
        "Welcome to scripted network",
        "Message of the day -",
        "MOTD line one",
        "MOTD line two",
        "End of /MOTD command",
        "Server maintenance scheduled",
    ] {
        let message = wait_for_status_message(&engine, &mut pending, status.id, needle);
        assert_eq!(message.kind, MessageKind::System);
        assert!(message.spans.iter().any(|span| !span.text.is_empty()));
    }
    wait_for_registered(&engine, &mut pending, ServerId(7));

    assert!(
        wait_for_condition(Duration::from_secs(1), || {
            // Ensure the engine is still alive after MOTD/NOTICE processing.
            engine
                .try_send(Command::SetActiveChannel {
                    server_id: ServerId(7),
                    channel_id: status.id,
                })
                .is_ok()
        }),
        "engine should accept commands after processing MOTD"
    );

    engine.shutdown();
    server.shutdown();
}

/// Minimal loopback server that sends a welcome, a two-line MOTD, and a
/// server-originated `NOTICE` after registration.
struct ScriptedStatusServer {
    addr: SocketAddr,
    stop: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

impl ScriptedStatusServer {
    fn spawn() -> io::Result<Self> {
        let listener = TcpListener::bind("127.0.0.1:0")?;
        let addr = listener.local_addr()?;
        listener.set_nonblocking(true)?;
        let stop = Arc::new(AtomicBool::new(false));
        let stop_thread = Arc::clone(&stop);
        let handle = thread::spawn(move || {
            let mut clients: Vec<JoinHandle<()>> = Vec::new();
            while !stop_thread.load(Ordering::Acquire) {
                match listener.accept() {
                    Ok((stream, _)) => {
                        let client_stop = Arc::clone(&stop_thread);
                        clients.push(thread::spawn(move || {
                            handle_scripted_client(stream, &client_stop);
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
            handle: Some(handle),
        })
    }

    fn addr(&self) -> SocketAddr {
        self.addr
    }

    fn shutdown(mut self) {
        self.stop.store(true, Ordering::Release);
        let _ = TcpStream::connect_timeout(&self.addr, Duration::from_millis(50));
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for ScriptedStatusServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        let _ = TcpStream::connect_timeout(&self.addr, Duration::from_millis(50));
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

fn write_line(stream: &mut TcpStream, line: &str) -> io::Result<()> {
    stream.write_all(line.as_bytes())?;
    stream.write_all(b"\r\n")?;
    stream.flush()
}

fn send_registration_burst(stream: &mut TcpStream, nick: &str) -> io::Result<()> {
    let srv = "script.zirc.local";
    write_line(
        stream,
        &format!(":{srv} 001 {nick} :Welcome to scripted network, {nick}"),
    )?;
    write_line(stream, &format!(":{srv} 002 {nick} :Your host is {srv}"))?;
    write_line(
        stream,
        &format!(":{srv} 003 {nick} :Created for status buffer tests"),
    )?;
    write_line(stream, &format!(":{srv} 004 {nick} {srv} test-1.0 o o"))?;
    write_line(
        stream,
        &format!(
            ":{srv} 005 {nick} CHANTYPES=# CASEMAPPING=ascii LINELEN=8191 :are supported by this server"
        ),
    )?;
    write_line(
        stream,
        &format!(":{srv} 375 {nick} :- {srv} Message of the day -"),
    )?;
    write_line(stream, &format!(":{srv} 372 {nick} :- MOTD line one"))?;
    write_line(stream, &format!(":{srv} 372 {nick} :- MOTD line two"))?;
    write_line(stream, &format!(":{srv} 376 {nick} :End of /MOTD command."))?;
    write_line(
        stream,
        &format!(":{srv} NOTICE * :Server maintenance scheduled"),
    )?;
    Ok(())
}

fn handle_scripted_client(mut stream: TcpStream, stop: &AtomicBool) {
    let _ = stream.set_read_timeout(Some(Duration::from_millis(50)));
    let _ = stream.set_nodelay(true);
    let cloned = match stream.try_clone() {
        Ok(c) => c,
        Err(_) => return,
    };
    let mut reader = BufReader::new(cloned);
    let mut buf = String::new();
    let mut nick = "alice".to_owned();
    let mut registered = false;

    while !stop.load(Ordering::Acquire) {
        buf.clear();
        match reader.read_line(&mut buf) {
            Ok(0) => break,
            Ok(_) => {
                let line = buf.trim_end_matches(['\r', '\n']);
                if line.is_empty() {
                    continue;
                }
                let upper = line.to_ascii_uppercase();
                if let Some(rest) = line.strip_prefix("NICK ") {
                    nick = rest.trim_start_matches(':').to_owned();
                } else if upper.starts_with("CAP ") {
                    let mut parts = line.splitn(3, ' ');
                    let _ = parts.next();
                    let sub = parts.next().unwrap_or("").to_ascii_uppercase();
                    let rest = parts.next().unwrap_or("");
                    match sub.as_str() {
                        "LS" => {
                            let _ = write_line(
                                &mut stream,
                                ":script.zirc.local CAP * LS :multi-prefix server-time message-tags",
                            );
                        }
                        "REQ" => {
                            let req = rest.strip_prefix(':').unwrap_or(rest);
                            let _ = write_line(
                                &mut stream,
                                &format!(":script.zirc.local CAP * ACK :{req}"),
                            );
                        }
                        "END" if !registered => {
                            registered = true;
                            let _ = send_registration_burst(&mut stream, &nick);
                        }
                        _ => {}
                    }
                } else if upper.starts_with("PING ") {
                    let token = line.split_once(' ').map(|(_, rest)| rest).unwrap_or("");
                    let _ = write_line(
                        &mut stream,
                        &format!(":script.zirc.local PONG script.zirc.local :{token}"),
                    );
                } else if upper == "QUIT" || upper.starts_with("QUIT ") {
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
