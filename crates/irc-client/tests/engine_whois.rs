//! Deterministic offline tests for WHOIS result routing and role/away member
//! projections (TASK-07.01).
//!
//! Uses a small scripted loopback server on `127.0.0.1:0` — zero internet.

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
use irc_core::{Command, ConnectionState, Event, NoticeSeverity, ServerId};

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

// ---------------------------------------------------------------------------
// Minimal scripted loopback server with configurable PREFIX and WHOIS replies.
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
struct ScriptConfig {
    server_name: String,
    names: Vec<String>,
    post_join_lines: Vec<String>,
    whois_lines: Vec<String>,
}

impl Default for ScriptConfig {
    fn default() -> Self {
        Self {
            server_name: "script.zirc.local".to_owned(),
            names: Vec::new(),
            post_join_lines: Vec::new(),
            whois_lines: Vec::new(),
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
                        let cfg = config.clone();
                        clients.push(thread::spawn(move || {
                            handle_client(stream, cfg, &client_stop, &client_recorded);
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
        self.recorded
            .lock()
            .map(|guard| guard.clone())
            .unwrap_or_default()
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

struct ClientState {
    nick: Option<String>,
    user_seen: bool,
    cap_active: bool,
    registered: bool,
}

impl ClientState {
    fn new() -> Self {
        Self {
            nick: None,
            user_seen: false,
            cap_active: false,
            registered: false,
        }
    }

    fn current_nick(&self) -> &str {
        self.nick.as_deref().unwrap_or("*")
    }
}

fn write_line(stream: &mut TcpStream, line: &str) -> io::Result<()> {
    stream.write_all(line.as_bytes())?;
    stream.write_all(b"\r\n")?;
    stream.flush()
}

fn send_welcome(stream: &mut TcpStream, config: &ScriptConfig, nick: &str) -> io::Result<()> {
    let srv = config.server_name.as_str();
    write_line(
        stream,
        &format!(":{srv} 001 {nick} :Welcome to zirc script network, {nick}"),
    )?;
    write_line(stream, &format!(":{srv} 002 {nick} :Your host is {srv}"))?;
    write_line(
        stream,
        &format!(":{srv} 003 {nick} :This server was created deterministically"),
    )?;
    write_line(stream, &format!(":{srv} 004 {nick} {srv} script-1.0 o o"))?;
    write_line(
        stream,
        &format!(
            ":{srv} 005 {nick} CHANTYPES=# PREFIX=(qaohv)~&@%+ CASEMAPPING=ascii LINELEN=512 :are supported by this server"
        ),
    )
}

fn maybe_welcome(
    stream: &mut TcpStream,
    config: &ScriptConfig,
    state: &mut ClientState,
) -> io::Result<()> {
    if !state.registered && !state.cap_active && state.nick.is_some() && state.user_seen {
        state.registered = true;
        let nick = state.current_nick().to_owned();
        send_welcome(stream, config, &nick)?;
    }
    Ok(())
}

fn handle_client(
    mut stream: TcpStream,
    config: ScriptConfig,
    stop: &AtomicBool,
    recorded: &Mutex<Vec<String>>,
) {
    let _ = stream.set_read_timeout(Some(Duration::from_millis(50)));
    let _ = stream.set_nodelay(true);
    let Ok(cloned) = stream.try_clone() else {
        return;
    };
    let mut reader = BufReader::new(cloned);
    let mut state = ClientState::new();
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
                if handle_command(&mut stream, &config, &line, &mut state).is_err() {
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

fn handle_command(
    stream: &mut TcpStream,
    config: &ScriptConfig,
    line: &str,
    state: &mut ClientState,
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
                write_line(
                    stream,
                    &format!(":{srv} CAP * LS :multi-prefix away-notify"),
                )?;
            }
            "REQ" => {
                let req = arg2.strip_prefix(':').unwrap_or(arg2);
                write_line(stream, &format!(":{srv} CAP * ACK :{req}"))?;
            }
            "END" => {
                state.cap_active = false;
                maybe_welcome(stream, config, state)?;
            }
            _ => {}
        },
        "NICK" => {
            let requested = arg1.strip_prefix(':').unwrap_or(arg1).to_owned();
            state.nick = Some(requested);
            maybe_welcome(stream, config, state)?;
        }
        "USER" => {
            state.user_seen = true;
            maybe_welcome(stream, config, state)?;
        }
        "PING" => {
            let token = arg1.strip_prefix(':').unwrap_or(arg1);
            write_line(stream, &format!(":{srv} PONG {srv} :{token}"))?;
        }
        "JOIN" => {
            let channel = arg1.strip_prefix(':').unwrap_or(arg1);
            let nick = state.current_nick().to_owned();
            write_line(stream, &format!(":{nick}!u@mock JOIN {channel}"))?;
            if !config.names.is_empty() {
                for chunk in config.names.chunks(150) {
                    write_line(
                        stream,
                        &format!(":{srv} 353 {nick} = {channel} :{}", chunk.join(" ")),
                    )?;
                }
                write_line(
                    stream,
                    &format!(":{srv} 366 {nick} {channel} :End of /NAMES list"),
                )?;
            }
            for extra in &config.post_join_lines {
                write_line(stream, extra)?;
            }
        }
        "PART" => {
            let channel = arg1.strip_prefix(':').unwrap_or(arg1);
            let nick = state.current_nick().to_owned();
            write_line(stream, &format!(":{nick}!u@mock PART {channel}"))?;
        }
        "WHOIS" => {
            let nick = arg1.strip_prefix(':').unwrap_or(arg1);
            for line in &config.whois_lines {
                let expanded = line.replace("{target}", nick);
                write_line(stream, &expanded)?;
            }
        }
        _ => {}
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[test]
fn names_roles_include_owner_admin_and_away_notify_updates() {
    let mut server = ScriptServer::spawn(ScriptConfig {
        names: vec![
            "~owner".to_owned(),
            "&admin".to_owned(),
            "@op".to_owned(),
            "%halfop".to_owned(),
            "+voice".to_owned(),
            "regular".to_owned(),
            "bob".to_owned(),
        ],
        post_join_lines: vec![
            ":bob!u@host AWAY :Gone fishing".to_owned(),
            ":bob!u@host AWAY".to_owned(),
        ],
        ..ScriptConfig::default()
    })
    .expect("spawn script server");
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
            name: "#team".to_owned(),
            key: None,
        })
        .expect("join #team");

    let added = wait_for(
        &engine,
        &mut pending,
        TIMEOUT,
        |event| matches!(event, Event::MembersDelta { added, .. } if added.len() >= 7),
    )
    .expect("NAMES should emit MembersDelta with all roles");
    match added {
        Event::MembersDelta { added, .. } => {
            let prefix = |nick: &str| {
                added
                    .iter()
                    .find(|member| member.nick == nick)
                    .and_then(|member| member.highest_prefix)
            };
            assert_eq!(prefix("owner"), Some('~'));
            assert_eq!(prefix("admin"), Some('&'));
            assert_eq!(prefix("op"), Some('@'));
            assert_eq!(prefix("halfop"), Some('%'));
            assert_eq!(prefix("voice"), Some('+'));
            assert_eq!(prefix("regular"), None);
        }
        other => panic!("unexpected event: {other:?}"),
    }

    let away = wait_for(&engine, &mut pending, TIMEOUT, |event| {
        matches!(
            event,
            Event::MembersDelta { updated, .. }
                if updated
                    .iter()
                    .any(|member| member.nick == "bob" && member.is_away)
        )
    })
    .expect("away-notify should set is_away=true");
    match away {
        Event::MembersDelta { updated, .. } => {
            assert!(
                updated
                    .iter()
                    .any(|member| member.nick == "bob" && member.is_away)
            );
        }
        other => panic!("unexpected event: {other:?}"),
    }

    let back = wait_for(&engine, &mut pending, TIMEOUT, |event| {
        matches!(
            event,
            Event::MembersDelta { updated, .. }
                if updated
                    .iter()
                    .any(|member| member.nick == "bob" && !member.is_away)
        )
    })
    .expect("unaway should clear is_away");
    match back {
        Event::MembersDelta { updated, .. } => {
            assert!(
                updated
                    .iter()
                    .any(|member| member.nick == "bob" && !member.is_away)
            );
        }
        other => panic!("unexpected event: {other:?}"),
    }

    engine.shutdown();
    server.stop_inner();
}

#[test]
fn whois_slash_command_routes_all_replies_into_one_notice() {
    let mut server = ScriptServer::spawn(ScriptConfig {
        whois_lines: vec![
            ":script.zirc.local 311 alice {target} bobuser host.example * :Bob Real".to_owned(),
            ":script.zirc.local 312 alice {target} irc.example :Example IRC server".to_owned(),
            ":script.zirc.local 313 alice {target} :is an IRC operator".to_owned(),
            ":script.zirc.local 317 alice {target} 42 1700000000 :seconds idle, signon time"
                .to_owned(),
            ":script.zirc.local 301 alice {target} :Gone fishing".to_owned(),
            ":script.zirc.local 318 alice {target} :End of /WHOIS list".to_owned(),
        ],
        ..ScriptConfig::default()
    })
    .expect("spawn script server");
    let engine = Engine::spawn(
        EngineConfig::default(),
        vec![server_config(22, server.addr().port(), "alice")],
    )
    .expect("spawn engine");
    let mut pending = VecDeque::new();
    wait_registered_nick(&engine, ServerId(22), "alice", &mut pending);

    engine
        .try_send(Command::ExecuteSlashCommand {
            server_id: ServerId(22),
            channel_id: None,
            raw_input: "/whois bob".to_owned(),
        })
        .expect("enqueue /whois");
    assert!(
        wait_for_condition(TIMEOUT, || {
            server
                .recorded_commands()
                .iter()
                .any(|line| line == "WHOIS bob")
        }),
        "engine should send WHOIS bob: {:?}",
        server.recorded_commands()
    );

    let notice = wait_for(&engine, &mut pending, TIMEOUT, |event| {
        matches!(
            event,
            Event::UserFriendlyNotice {
                severity: NoticeSeverity::Info,
                title,
                ..
            } if title == "WHOIS bob"
        )
    })
    .expect("318 should emit a WHOIS notice");
    match notice {
        Event::UserFriendlyNotice { body, .. } => {
            for expected in [
                "bob",
                "bobuser@host.example",
                "Bob Real",
                "irc.example",
                "Example IRC server",
                "Operator: yes",
                "Idle: 42 s",
                "Gone fishing",
            ] {
                assert!(
                    body.contains(expected),
                    "WHOIS notice body missing {expected:?}: {body:?}"
                );
            }
        }
        other => panic!("unexpected event: {other:?}"),
    }

    engine.shutdown();
    server.stop_inner();
}
