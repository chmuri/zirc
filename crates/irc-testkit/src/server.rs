//! Local loopback IRCv3 mock server (`127.0.0.1:0` only — zero internet access).

use std::io::{self, BufRead, BufReader, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

/// Default server hostname reported in numeric replies.
pub const DEFAULT_SERVER_NAME: &str = "mock.zirc.local";

/// Default IRCv3 capability list advertised by `CAP LS 302`.
pub const DEFAULT_CAPS: &str =
    "multi-prefix sasl=PLAIN server-time message-tags batch draft/chathistory";

/// Built-in fault and edge-case injection scenarios.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum FaultScenario {
    /// Normal IRCv3 server behavior.
    #[default]
    None,
    /// Respond with `433 ERR_NICKNAMEINUSE` to the first `NICK` matching the configured value
    /// (or any first `NICK` if `None`).
    NickInUse { nick: Option<String> },
    /// Respond with `904 ERR_SASLFAIL` after `AUTHENTICATE <payload>`.
    SaslFail,
    /// Silently ignore client `PING` commands (simulates a half-open connection).
    IgnorePing,
    /// Close the socket after reading `lines` client commands (simulates abrupt EOF).
    DropAfterLines(usize),
    /// Send `count` `PRIVMSG` lines upon `JOIN` (optionally wrapped in `BATCH +chathistory`).
    BurstOnJoin { count: usize, batched: bool },
}

/// Configuration for [`MockIrcServer`].
#[derive(Debug, Clone)]
pub struct MockConfig {
    /// Server hostname used in numeric replies and `PONG`.
    pub server_name: String,
    /// Capabilities advertised in `CAP LS 302`.
    pub caps: String,
    /// Optional fault or burst scenario.
    pub scenario: FaultScenario,
    /// Optional `NAMES` tokens (`353`/`366`) sent after a successful `JOIN`.
    /// Empty by default so existing clients see the legacy behavior.
    pub names_on_join: Vec<String>,
    /// Optional raw IRC lines sent right after a successful `JOIN`.
    /// Empty by default so existing clients see the legacy behavior.
    pub post_join_lines: Vec<String>,
    /// Raw IRC lines sent in response to `PRIVMSG *playback`.
    pub playback_lines: Vec<String>,
    /// Echo client `PRIVMSG` lines back with a `msgid` tag (simulates `echo-message`).
    /// Disabled by default so existing clients see the legacy behavior.
    pub echo_privmsg: bool,
    /// Reply to the next `PRIVMSG` with the given error numeric instead of echoing.
    pub fail_privmsg_with_numeric: Option<u16>,
    /// Reply to the next `PRIVMSG` with an IRCv3 `FAIL PRIVMSG` standard reply.
    pub fail_privmsg_with_fail: bool,
    /// Optional opt-in `LIST` reply entries `(channel, user_count, topic)`.
    /// When empty the mock ignores `LIST` (legacy behavior).
    pub list_response: Vec<(String, u32, String)>,
    /// Optional numeric error reply to every `JOIN` (e.g. `473`, `474`, `475`).
    pub join_error: Option<u16>,
}

impl Default for MockConfig {
    fn default() -> Self {
        Self {
            server_name: DEFAULT_SERVER_NAME.to_owned(),
            caps: DEFAULT_CAPS.to_owned(),
            scenario: FaultScenario::None,
            names_on_join: Vec::new(),
            post_join_lines: Vec::new(),
            playback_lines: Vec::new(),
            echo_privmsg: false,
            fail_privmsg_with_numeric: None,
            fail_privmsg_with_fail: false,
            list_response: Vec::new(),
            join_error: None,
        }
    }
}

/// Local loopback IRCv3 mock server listening strictly on `127.0.0.1:0`.
#[derive(Debug)]
pub struct MockIrcServer {
    addr: SocketAddr,
    stop: Arc<AtomicBool>,
    recorded: Arc<Mutex<Vec<String>>>,
    handle: Option<JoinHandle<()>>,
}

impl MockIrcServer {
    /// Spawns a background loopback listener with default IRCv3 configuration.
    pub fn spawn() -> io::Result<Self> {
        Self::spawn_with(MockConfig::default())
    }

    /// Spawns a background loopback listener with custom [`MockConfig`].
    pub fn spawn_with(config: MockConfig) -> io::Result<Self> {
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
                    Ok((stream, _peer)) => {
                        let client_stop = Arc::clone(&stop_thread);
                        let client_recorded = Arc::clone(&recorded_thread);
                        let client_cfg = config.clone();
                        let t = thread::spawn(move || {
                            handle_client(stream, &client_cfg, &client_stop, &client_recorded);
                        });
                        clients.push(t);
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

    /// Returns the bound `127.0.0.1:<ephemeral>` socket address.
    #[must_use]
    pub const fn addr(&self) -> SocketAddr {
        self.addr
    }

    /// Returns a snapshot of all raw command lines received from clients.
    #[must_use]
    pub fn recorded_commands(&self) -> Vec<String> {
        match self.recorded.lock() {
            Ok(guard) => guard.clone(),
            Err(poisoned) => poisoned.into_inner().clone(),
        }
    }

    /// Clears the recorded command buffer.
    pub fn clear_recorded_commands(&self) {
        match self.recorded.lock() {
            Ok(mut guard) => guard.clear(),
            Err(poisoned) => poisoned.into_inner().clear(),
        }
    }

    /// Signals the mock server to terminate and joins its listener and client threads.
    pub fn shutdown(mut self) {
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

impl Drop for MockIrcServer {
    fn drop(&mut self) {
        self.stop_inner();
    }
}

struct ClientState {
    nick: Option<String>,
    user_seen: bool,
    cap_active: bool,
    registered: bool,
    sasl_pending: bool,
    nick_rejected_once: bool,
    lines_seen: usize,
    echo_counter: usize,
}

impl ClientState {
    fn new() -> Self {
        Self {
            nick: None,
            user_seen: false,
            cap_active: false,
            registered: false,
            sasl_pending: false,
            nick_rejected_once: false,
            lines_seen: 0,
            echo_counter: 0,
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

fn send_welcome(stream: &mut TcpStream, srv: &str, nick: &str) -> io::Result<()> {
    write_line(
        stream,
        &format!(":{srv} 001 {nick} :Welcome to zirc mock network, {nick}"),
    )?;
    write_line(
        stream,
        &format!(":{srv} 002 {nick} :Your host is {srv}, running zirc-testkit"),
    )?;
    write_line(
        stream,
        &format!(":{srv} 003 {nick} :This server was created deterministically"),
    )?;
    write_line(
        stream,
        &format!(":{srv} 004 {nick} {srv} zirc-testkit-1.0 o o"),
    )?;
    write_line(
        stream,
        &format!(
            ":{srv} 005 {nick} CHANTYPES=# PREFIX=(ov)@+ CASEMAPPING=ascii LINELEN=8191 :are supported by this server"
        ),
    )
}

fn send_burst(stream: &mut TcpStream, target: &str, count: usize, batched: bool) -> io::Result<()> {
    if batched {
        write_line(stream, &format!("BATCH +chathistory chathistory {target}"))?;
    }
    for i in 0..count {
        if batched {
            write_line(
                stream,
                &format!("@batch=chathistory :bot!bot@mock PRIVMSG {target} :burst message #{i}"),
            )?;
        } else {
            write_line(
                stream,
                &format!(":bot!bot@mock PRIVMSG {target} :burst message #{i}"),
            )?;
        }
    }
    if batched {
        write_line(stream, "BATCH -chathistory")?;
    }
    Ok(())
}

fn handle_client(
    mut stream: TcpStream,
    config: &MockConfig,
    stop: &AtomicBool,
    recorded: &Mutex<Vec<String>>,
) {
    let _ = stream.set_read_timeout(Some(Duration::from_millis(50)));
    let _ = stream.set_nodelay(true);
    let cloned = match stream.try_clone() {
        Ok(c) => c,
        Err(_) => return,
    };
    let mut reader = BufReader::new(cloned);
    let mut state = ClientState::new();
    let mut buf = String::new();
    let srv = config.server_name.as_str();

    while !stop.load(Ordering::Acquire) {
        buf.clear();
        match reader.read_line(&mut buf) {
            Ok(0) => break,
            Ok(_) => {
                let line = buf.trim_end_matches(['\r', '\n']);
                if line.is_empty() {
                    continue;
                }
                if let Ok(mut guard) = recorded.lock() {
                    guard.push(line.to_owned());
                }
                state.lines_seen += 1;

                if let FaultScenario::DropAfterLines(limit) = config.scenario {
                    if state.lines_seen >= limit {
                        break;
                    }
                }

                if handle_command(&mut stream, srv, line, config, &mut state).is_err() {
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
    srv: &str,
    line: &str,
    config: &MockConfig,
    state: &mut ClientState,
) -> io::Result<()> {
    let mut parts = line.splitn(3, ' ');
    let cmd = parts.next().unwrap_or("").to_ascii_uppercase();
    let arg1 = parts.next().unwrap_or("");
    let arg2 = parts.next().unwrap_or("");

    match cmd.as_str() {
        "CAP" => {
            let sub = arg1.to_ascii_uppercase();
            match sub.as_str() {
                "LS" => {
                    state.cap_active = true;
                    write_line(stream, &format!(":{srv} CAP * LS :{}", config.caps))?;
                }
                "REQ" => {
                    let req = arg2.strip_prefix(':').unwrap_or(arg2);
                    write_line(stream, &format!(":{srv} CAP * ACK :{req}"))?;
                }
                "END" => {
                    state.cap_active = false;
                    if !state.registered && state.nick.is_some() && state.user_seen {
                        state.registered = true;
                        send_welcome(stream, srv, state.current_nick())?;
                    }
                }
                _ => {}
            }
        }
        "AUTHENTICATE" => {
            if arg1.eq_ignore_ascii_case("PLAIN") {
                state.sasl_pending = true;
                write_line(stream, "AUTHENTICATE +")?;
            } else if state.sasl_pending {
                state.sasl_pending = false;
                let nick = state.current_nick().to_owned();
                if matches!(config.scenario, FaultScenario::SaslFail) {
                    write_line(
                        stream,
                        &format!(":{srv} 904 {nick} :SASL authentication failed"),
                    )?;
                } else {
                    write_line(
                        stream,
                        &format!(
                            ":{srv} 900 {nick} {nick}!u@mock {nick} :You are now logged in as {nick}"
                        ),
                    )?;
                    write_line(
                        stream,
                        &format!(":{srv} 903 {nick} :SASL authentication successful"),
                    )?;
                }
            }
        }
        "NICK" => {
            let requested = arg1.strip_prefix(':').unwrap_or(arg1).to_owned();
            let should_reject = match &config.scenario {
                FaultScenario::NickInUse { nick } if !state.nick_rejected_once => {
                    nick.as_deref().is_none_or(|n| n == requested)
                }
                _ => false,
            };
            if should_reject {
                state.nick_rejected_once = true;
                write_line(
                    stream,
                    &format!(":{srv} 433 * {requested} :Nickname is already in use"),
                )?;
            } else {
                state.nick = Some(requested);
                if !state.registered && !state.cap_active && state.user_seen {
                    state.registered = true;
                    send_welcome(stream, srv, state.current_nick())?;
                }
            }
        }
        "USER" => {
            state.user_seen = true;
            if !state.registered && !state.cap_active && state.nick.is_some() {
                state.registered = true;
                send_welcome(stream, srv, state.current_nick())?;
            }
        }
        "PING" => {
            if !matches!(config.scenario, FaultScenario::IgnorePing) {
                let token = arg1.strip_prefix(':').unwrap_or(arg1);
                write_line(stream, &format!(":{srv} PONG {srv} :{token}"))?;
            }
        }
        "PONG" => {}
        "JOIN" => {
            let channel = arg1.strip_prefix(':').unwrap_or(arg1);
            let nick = state.current_nick().to_owned();
            if let Some(code) = config.join_error {
                write_line(
                    stream,
                    &format!(":{srv} {code} {nick} {channel} :Cannot join channel"),
                )?;
                return Ok(());
            }
            write_line(stream, &format!(":{nick}!u@mock JOIN {channel}"))?;
            if !config.names_on_join.is_empty() {
                write_line(
                    stream,
                    &format!(
                        ":{srv} 353 {nick} = {channel} :{}",
                        config.names_on_join.join(" ")
                    ),
                )?;
                write_line(
                    stream,
                    &format!(":{srv} 366 {nick} {channel} :End of /NAMES list"),
                )?;
            }
            if let FaultScenario::BurstOnJoin { count, batched } = config.scenario {
                send_burst(stream, channel, count, batched)?;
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
        "PRIVMSG" | "TAGMSG" => {
            // Recorded above; optional opt-in echo/error simulation for delivery tests.
            if cmd == "PRIVMSG" {
                let stripped = if line.starts_with('@') {
                    line.split_once(' ').map(|(_, rest)| rest).unwrap_or(line)
                } else {
                    line
                };
                let mut parts = stripped.splitn(3, ' ');
                let _ = parts.next();
                let target = parts.next().unwrap_or("");
                let text = parts.next().unwrap_or("").strip_prefix(':').unwrap_or("");
                let nick = state.current_nick().to_owned();
                if target.eq_ignore_ascii_case("*playback") {
                    for playback_line in &config.playback_lines {
                        write_line(stream, playback_line)?;
                    }
                } else if let Some(code) = config.fail_privmsg_with_numeric {
                    write_line(
                        stream,
                        &format!(":{srv} {code} {nick} {target} :Cannot send to target"),
                    )?;
                } else if config.fail_privmsg_with_fail {
                    write_line(
                        stream,
                        &format!(
                            "FAIL PRIVMSG ERR_CANNOTSENDTOCHAN {target} :Cannot send to target"
                        ),
                    )?;
                } else if config.echo_privmsg {
                    state.echo_counter += 1;
                    write_line(
                        stream,
                        &format!(
                            "@msgid=mock-echo-{} :{nick}!u@mock PRIVMSG {target} :{text}",
                            state.echo_counter
                        ),
                    )?;
                }
            }
        }
        "LIST" => {
            if !config.list_response.is_empty() {
                let nick = state.current_nick().to_owned();
                write_line(stream, &format!(":{srv} 321 {nick} Channel :Channel list"))?;
                for (channel, users, topic) in &config.list_response {
                    write_line(
                        stream,
                        &format!(":{srv} 322 {nick} {channel} {users} :{topic}"),
                    )?;
                }
                write_line(stream, &format!(":{srv} 323 {nick} :End of /LIST"))?;
            }
        }
        "CHATHISTORY" => {
            let mut rest = line.split_whitespace();
            let _ = rest.next(); // CHATHISTORY
            let _ = rest.next(); // LATEST / BEFORE / AFTER
            let target = rest.next().unwrap_or("#test");
            send_burst(stream, target, 2, true)?;
        }
        "QUIT" => {
            write_line(stream, &format!("ERROR :Closing Link: {srv} (Client Quit)"))?;
        }
        _ => {}
    }

    Ok(())
}
