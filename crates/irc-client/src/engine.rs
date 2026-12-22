//! Engine coordinator thread wiring the low-level `irc-client` building blocks
//! to the typed `irc-core` `Command`/`Event` contract (ADR-0005).
//!
//! All networking runs on plain `std::thread` workers and bounded
//! `std::sync::mpsc::sync_channel` queues — there is no `tokio` runtime here.

use std::collections::{BTreeMap, BTreeSet, HashSet, VecDeque};
use std::fmt;
use std::fmt::Write as _;
use std::io::{self, Read, Write};
use std::net::TcpStream;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, SyncSender, TryRecvError, TrySendError};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use irc_core::QuickSwitchKind;
use irc_core::coalesce::{CoalesceMeta, DEFAULT_COALESCE_WINDOW_MS, MessageKind, should_coalesce};
use irc_core::command::{
    SlashCommand, SlashCommandError, help_detail, help_lines, parse_slash_command,
};
use irc_core::export::{
    ExportFormat, export_json, export_markdown, export_txt, format_log_line, plain_text,
};
use irc_core::fuzzy::{QuickSwitchCandidate, rank_quick_switch};
use irc_core::human_errors::translate_irc_error;
use irc_core::irc_format::{
    MAX_FORMAT_INPUT_LEN, SpanKind, TextSpan, TextStyle, ThemeId, generate_avatar_svg, nick_color,
    parse_formatted, parse_formatted_with_mentions, sanitize_remote_text,
};
use irc_core::scrollback::{DEFAULT_MAX_MESSAGES, ScrollbackBuffer};
use irc_core::search::{ParsedSearchQuery, search_scrollback};
use irc_core::state::{ChannelMember, ChannelState, NetworkState};
use irc_core::{
    CapToggles, CaseMapping, ChannelId, ChannelListEntry, ChannelSummary, ChatMessageView, Command,
    ConfigPatch, ConnectionState, DeliveryState, DisconnectReason, Event, EventBatch, MemberView,
    MessagesPatch, MsgId, NickKey, NoticeSeverity, RawLogDirection, RawLogEntry, SearchHit,
    SearchScope, ServerId, ServerPatch, SuggestedAction, SystemEventKind, TypingState,
    UiServerProfile,
};
use irc_proto::{
    FallbackEncoding, OwnedMessage, ProtoError, escape_tag_value, parse_raw_message, split_privmsg,
    validate_wire_token,
};

use crate::batcher::{DEFAULT_BATCH_MAX_EVENTS, DEFAULT_BATCH_WINDOW};
use crate::cap::{CapAction, CapNegotiator};
use crate::rate_limit::{
    DEFAULT_REFILL_INTERVAL, MAX_QUEUE_CAPACITY, Priority, QueueFull, RateLimiter, classify_command,
};
use crate::reconnect::ReconnectBackoff;
use crate::sasl::{SaslAction, SaslClient, SaslCredentials, SaslMechanism};
use crate::session::{SessionCommand, SessionConfig, SessionEvent, SessionIo};
use crate::transport::tls::RustlsConnector;
use crate::transport::{ProxyConfig, ProxyKind, TlsMode, TransportConfig, connect_transport};
use crate::watchdog::{PingWatchdog, WatchdogAction};
use crate::{ClientError, EngineConfig, TlsConnector, TlsFailureKind, TransportStream};

/// Input command queue capacity between UI and coordinator.
pub const COMMAND_QUEUE_CAPACITY: usize = 256;
/// Output event batch queue capacity between coordinator and UI.
pub const EVENT_QUEUE_CAPACITY: usize = 128;
/// Inbound session event capacity (matches [`SessionConfig`] default).
pub const SESSION_INBOUND_CAPACITY: usize = 512;

/// Coordinator wake-up interval for watchdog, batcher, backoff and rate-limiter ticks.
const TICK_INTERVAL: Duration = Duration::from_millis(10);
/// Short socket read timeout so the shared transport lock is released regularly.
const STREAM_READ_TIMEOUT: Duration = Duration::from_millis(20);
/// TCP/TLS connection establishment timeout.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
/// Write timeout for outbound frames.
const WRITE_TIMEOUT: Duration = Duration::from_secs(15);
/// Burst size allowing a complete registration handshake before throttling.
const ENGINE_RATE_BURST: usize = 8;
/// Small delay before closing a user-disconnected session so a queued `QUIT` can flush.
const USER_QUIT_GRACE: Duration = Duration::from_millis(25);
/// Display name of the per-network server status buffer.
const STATUS_BUFFER_NAME: &str = "Status";
/// Default sender label for generated server status entries.
const STATUS_SENDER: &str = "Status";
/// Short grace window before publishing `Registered` so the initial 001-005
/// status entries are queued ahead of the connection-state event.
const REGISTERED_STATUS_GRACE: Duration = Duration::from_millis(25);
/// Hard per-request ceiling for local and remote (`CHATHISTORY`) history windows.
const MAX_HISTORY_LIMIT: usize = 100;
/// Hard per-request ceiling for local scrollback search results.
const MAX_SEARCH_LIMIT: usize = 100;
/// Hard ceiling for flat thread replies returned by [`Command::OpenThread`].
const MAX_THREAD_REPLIES: usize = 200;
/// Maximum characters of quoted source text in the no-`draft/reply` fallback.
const MAX_QUOTE_TEXT_CHARS: usize = 160;
/// Timeout after which an unconfirmed `echo-message` delivery is marked failed.
const PENDING_DELIVERY_TIMEOUT: Duration = Duration::from_secs(30);
/// Minimum interval between server `LIST` requests triggered by `/list`.
const LIST_THROTTLE: Duration = Duration::from_secs(5);
/// Maximum number of cached `RPL_LIST` entries retained per server.
const MAX_LIST_ENTRIES: usize = 10_000;
/// Idle timeout after which a `LIST` stream with no new `322` entries finishes.
const LIST_TIMEOUT: Duration = Duration::from_secs(15);
/// Hard safety ceiling for a single `LIST` stream duration.
const LIST_MAX_DURATION: Duration = Duration::from_secs(180);
/// Minimum interval between incremental `ChannelListResults` delta flushes.
const LIST_FLUSH_INTERVAL: Duration = Duration::from_millis(500);
/// Maximum dirty entries buffered before flushing an incremental delta.
const LIST_FLUSH_BATCH: usize = 200;
/// Maximum topic bytes stored per listed channel entry.
const MAX_LIST_TOPIC_BYTES: usize = 512;
/// Maximum raw protocol lines retained in the diagnostics ring buffer.
const RAW_LOG_CAPACITY: usize = 1000;
/// Default/maximum number of raw log entries returned for one request.
const MAX_RAW_LOG_LIMIT: usize = 1000;
/// Maximum raw line bytes retained before UTF-8-safe truncation.
const RAW_LOG_MAX_LINE_BYTES: usize = 1024;
/// First reserved `ChannelId` for per-network status buffers (`2^48`).
///
/// Regular channel/DM IDs are allocated monotonically starting at `1` (see
/// [`ensure_channel`]), while status buffers use `base + server_id`. The base
/// is large enough to avoid collisions in practice and stays below the
/// JavaScript `Number.MAX_SAFE_INTEGER` (`2^53 - 1`) so the numeric id survives
/// the JSON/IPC round-trip without precision loss.
const STATUS_CHANNEL_ID_BASE: u64 = 1 << 48;

/// Lightweight per-server proxy settings mirrored from persisted config.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EngineProxyConfig {
    /// Proxy protocol kind (`socks5` or `http`).
    pub kind: String,
    /// Proxy hostname or IP literal.
    pub host: String,
    /// Proxy TCP port (`1..=65535`).
    pub port: u16,
}

/// Lightweight per-server configuration accepted by [`Engine::spawn`].
///
/// `irc-client` intentionally does not depend on `irc-store`; callers map their
/// persisted store configuration into this type. The SASL and server passwords
/// are redacted in `Debug` output and never logged.
#[derive(Clone, PartialEq, Eq)]
pub struct EngineServerConfig {
    /// Strongly typed server identifier used in the `Command`/`Event` contract.
    pub server_id: ServerId,
    /// Human-friendly display name.
    pub name: String,
    /// DNS hostname or IP literal of the IRC server.
    pub host: String,
    /// TCP port (typically `6697` for TLS or `6667` for plaintext).
    pub port: u16,
    /// Transport security mode.
    pub tls_mode: TlsMode,
    /// Primary nickname to request during registration.
    pub nick: String,
    /// Alternate nicknames tried after `433 ERR_NICKNAMEINUSE`.
    pub alt_nicks: Vec<String>,
    /// Optional `USER` username (falls back to `nick`).
    pub username: Option<String>,
    /// Optional `USER` real name (falls back to `nick`).
    pub realname: Option<String>,
    /// SASL account name; enables SASL PLAIN when paired with a password.
    pub sasl_username: Option<String>,
    /// SASL password; redacted in `Debug` output.
    pub sasl_password: Option<String>,
    /// Optional SASL mechanism (`PLAIN` by default when credentials exist, or `EXTERNAL`).
    pub sasl_mechanism: Option<String>,
    /// Optional server connection password (`PASS`); redacted in `Debug` output.
    pub server_password: Option<String>,
    /// Optional persisted profile identifier used as the chat log network directory.
    pub profile_id: Option<String>,
    /// Connect automatically after startup / profile save.
    pub autoconnect: bool,
    /// Raw IRC lines executed after registration.
    pub perform: Vec<String>,
    /// Automatic reconnect after network errors.
    pub reconnect: bool,
    /// Optional per-server proxy override (SOCKS5 or HTTP CONNECT).
    pub proxy: Option<EngineProxyConfig>,
    /// Wire encoding fallback (`utf-8`, `windows-1250`, `iso-8859-2`).
    pub encoding: String,
    /// Per-network max message payload bytes before splitting.
    pub byte_limit: usize,
    /// Channels to auto-join after registration (`#chan` or `#chan:key`).
    pub auto_join: Vec<String>,
}

impl fmt::Debug for EngineServerConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("EngineServerConfig")
            .field("server_id", &self.server_id)
            .field("name", &self.name)
            .field("host", &self.host)
            .field("port", &self.port)
            .field("tls_mode", &self.tls_mode)
            .field("nick", &self.nick)
            .field("alt_nicks", &self.alt_nicks)
            .field("username", &self.username)
            .field("realname", &self.realname)
            .field("sasl_username", &self.sasl_username)
            .field("sasl_password", &"[REDACTED]")
            .field("sasl_mechanism", &self.sasl_mechanism)
            .field("server_password", &"[REDACTED]")
            .field("profile_id", &self.profile_id)
            .field("autoconnect", &self.autoconnect)
            .field("perform_count", &self.perform.len())
            .field("reconnect", &self.reconnect)
            .field("proxy_configured", &self.proxy.is_some())
            .field("encoding", &self.encoding)
            .field("byte_limit", &self.byte_limit)
            .field("auto_join_count", &self.auto_join.len())
            .finish()
    }
}

impl EngineServerConfig {
    /// Creates a minimal server configuration without SASL credentials.
    #[must_use]
    pub fn new(
        server_id: ServerId,
        host: impl Into<String>,
        port: u16,
        tls_mode: TlsMode,
        nick: impl Into<String>,
    ) -> Self {
        let host = host.into();
        let name = host.clone();
        Self {
            server_id,
            name,
            host,
            port,
            tls_mode,
            nick: nick.into(),
            alt_nicks: Vec::new(),
            username: None,
            realname: None,
            sasl_username: None,
            sasl_password: None,
            sasl_mechanism: None,
            server_password: None,
            profile_id: None,
            autoconnect: false,
            perform: Vec::new(),
            reconnect: true,
            proxy: None,
            encoding: "utf-8".to_owned(),
            byte_limit: 400,
            auto_join: Vec::new(),
        }
    }

    /// Attaches the persisted profile identifier used for log file directories.
    #[must_use]
    pub fn with_profile_id(mut self, profile_id: impl Into<String>) -> Self {
        self.profile_id = Some(profile_id.into());
        self
    }

    /// Attaches SASL PLAIN credentials to this configuration.
    #[must_use]
    pub fn with_sasl(mut self, username: impl Into<String>, password: impl Into<String>) -> Self {
        self.sasl_username = Some(username.into());
        self.sasl_password = Some(password.into());
        self
    }

    fn sasl_credentials(&self) -> Option<SaslCredentials> {
        match (&self.sasl_username, &self.sasl_password) {
            (Some(username), Some(password)) => Some(SaslCredentials {
                username: username.clone(),
                password: password.clone(),
            }),
            _ => None,
        }
    }

    fn sasl_client(&self) -> Option<SaslClient> {
        let mechanism = self
            .sasl_mechanism
            .as_deref()
            .map(|value| value.trim().to_ascii_uppercase());
        match mechanism.as_deref() {
            Some("EXTERNAL") => Some(SaslClient::new(SaslMechanism::External, None, true)),
            Some("PLAIN") | None => self
                .sasl_credentials()
                .map(|creds| SaslClient::new(SaslMechanism::Plain, Some(creds), true)),
            _ => None,
        }
    }

    fn fallback_encoding(&self) -> FallbackEncoding {
        match self.encoding.trim().to_ascii_lowercase().as_str() {
            "windows-1250" => FallbackEncoding::Windows1250,
            "iso-8859-2" => FallbackEncoding::Iso8859_2,
            "iso-8859-1" => FallbackEncoding::Iso8859_1,
            _ => FallbackEncoding::Utf8Lossy,
        }
    }

    fn profile_id_or_default(&self) -> String {
        self.profile_id
            .clone()
            .filter(|id| !id.trim().is_empty())
            .unwrap_or_else(|| format!("server-{}", self.server_id.0))
    }

    fn display_name(&self) -> String {
        if self.name.trim().is_empty() {
            self.profile_id_or_default()
        } else {
            self.name.clone()
        }
    }

    /// Builds the secret-free profile metadata sent to the UI.
    fn to_ui_profile(&self) -> UiServerProfile {
        UiServerProfile {
            server_id: self.server_id,
            profile_id: self.profile_id_or_default(),
            name: self.display_name(),
            host: self.host.clone(),
            port: self.port,
            tls: self.tls_mode == TlsMode::Tls,
            accent_color: None,
            accent_fg: None,
            nick: self.nick.clone(),
            alt_nicks: self.alt_nicks.clone(),
            username: self.username.clone(),
            realname: self.realname.clone(),
            sasl_username: self.sasl_username.clone(),
            sasl_mechanism: self.sasl_mechanism.clone(),
            has_sasl_password: self
                .sasl_password
                .as_deref()
                .is_some_and(|value| !value.is_empty()),
            has_server_password: self
                .server_password
                .as_deref()
                .is_some_and(|value| !value.is_empty()),
            autoconnect: self.autoconnect,
            perform: self.perform.clone(),
            reconnect: self.reconnect,
            proxy_kind: self.proxy.as_ref().map(|proxy| proxy.kind.clone()),
            proxy_host: self.proxy.as_ref().map(|proxy| proxy.host.clone()),
            proxy_port: self.proxy.as_ref().map(|proxy| proxy.port),
            encoding: self.encoding.clone(),
            byte_limit: self.byte_limit,
            auto_join: self
                .auto_join
                .iter()
                .map(|entry| match entry.split_once(':') {
                    Some((channel, _key)) if !channel.is_empty() => channel.to_owned(),
                    _ => entry.clone(),
                })
                .collect(),
        }
    }

    /// Creates a fresh engine configuration from a saved server patch.
    fn from_patch(server_id: ServerId, patch: &ServerPatch) -> Result<Self, String> {
        let mut config = Self::new(
            server_id,
            patch.host.clone().unwrap_or_default(),
            patch.port.unwrap_or(6697),
            if patch.tls.unwrap_or(true) {
                TlsMode::Tls
            } else {
                TlsMode::PlainInsecure
            },
            patch.nick.clone().unwrap_or_default(),
        );
        config.apply_patch(patch)?;
        Ok(config)
    }

    /// Applies a validated server patch in place.
    fn apply_patch(&mut self, patch: &ServerPatch) -> Result<(), String> {
        self.profile_id = Some(patch.id.clone());
        if let Some(value) = &patch.name {
            self.name = value.clone();
        } else if self.name.trim().is_empty() {
            self.name = patch.id.clone();
        }
        if let Some(value) = &patch.host {
            self.host = value.clone();
        }
        if let Some(value) = patch.port {
            self.port = value;
        }
        if let Some(value) = patch.tls {
            self.tls_mode = if value {
                TlsMode::Tls
            } else {
                TlsMode::PlainInsecure
            };
        }
        if let Some(value) = &patch.nick {
            self.nick = value.clone();
        }
        if let Some(value) = &patch.alt_nicks {
            self.alt_nicks = value
                .iter()
                .map(|nick| nick.trim().to_owned())
                .filter(|nick| !nick.is_empty())
                .collect();
        }
        if let Some(value) = &patch.username {
            self.username = non_empty_config_value(value);
        }
        if let Some(value) = &patch.realname {
            self.realname = non_empty_config_value(value);
        }
        if let Some(value) = &patch.sasl_username {
            self.sasl_username = non_empty_config_value(value);
        }
        if let Some(value) = &patch.sasl_password {
            self.sasl_password = if value.is_empty() {
                None
            } else {
                Some(value.clone())
            };
        }
        if let Some(value) = &patch.sasl_mechanism {
            self.sasl_mechanism = non_empty_config_value(&value.trim().to_ascii_uppercase());
        }
        if let Some(value) = &patch.server_password {
            self.server_password = if value.is_empty() {
                None
            } else {
                Some(value.clone())
            };
        }
        if let Some(value) = patch.autoconnect {
            self.autoconnect = value;
        }
        if let Some(value) = &patch.perform {
            self.perform = value
                .iter()
                .map(|line| line.trim().to_owned())
                .filter(|line| !line.is_empty())
                .collect();
        }
        if let Some(value) = patch.reconnect {
            self.reconnect = value;
        }
        if let Some(value) = &patch.encoding {
            self.encoding = value.clone();
        }
        if let Some(value) = patch.byte_limit {
            self.byte_limit = value;
        }
        if let Some(value) = &patch.auto_join {
            let previous = self.auto_join.clone();
            self.auto_join = value
                .iter()
                .map(|entry| merge_auto_join_patch_key(entry, &previous))
                .collect();
        }
        if patch.proxy_enabled == Some(false) {
            self.proxy = None;
        } else {
            let wants_proxy = patch.proxy_enabled == Some(true) || self.proxy.is_some();
            if wants_proxy {
                let mut current = self.proxy.clone().unwrap_or(EngineProxyConfig {
                    kind: "socks5".to_owned(),
                    host: String::new(),
                    port: 1080,
                });
                if let Some(kind) = &patch.proxy_kind {
                    current.kind = kind.clone();
                }
                if let Some(host) = &patch.proxy_host {
                    current.host = host.clone();
                }
                if let Some(port) = patch.proxy_port {
                    current.port = port;
                }
                if current.host.trim().is_empty() {
                    return Err(
                        "server proxy_host must not be empty when proxy is enabled".to_owned()
                    );
                }
                if current.port == 0 {
                    return Err("server proxy_port must be between 1 and 65535".to_owned());
                }
                self.proxy = Some(current);
            }
        }
        if self.host.trim().is_empty() {
            return Err(format!("server '{}' requires a non-empty host", patch.id));
        }
        if self.nick.trim().is_empty() {
            return Err(format!("server '{}' requires a non-empty nick", patch.id));
        }
        Ok(())
    }
}

fn non_empty_config_value(value: &str) -> Option<String> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_owned())
    }
}

fn merge_auto_join_patch_key(entry: &str, previous: &[String]) -> String {
    let trimmed = entry.trim();
    let (channel, explicit_key) = split_auto_join_entry(trimmed);
    if explicit_key.is_some() {
        return trimmed.to_owned();
    }
    for old in previous {
        let (old_channel, old_key) = split_auto_join_entry(old);
        if old_channel == channel {
            if let Some(key) = old_key {
                return format!("{channel}:{key}");
            }
        }
    }
    channel.to_owned()
}

fn split_auto_join_entry(entry: &str) -> (&str, Option<&str>) {
    match entry.split_once(':') {
        Some((channel, key)) if !channel.is_empty() && !key.is_empty() => (channel, Some(key)),
        _ => (entry, None),
    }
}

/// Persistence hook invoked by the coordinator for validated configuration patches.
///
/// `irc-client` intentionally does not depend on `irc-store`; the UI adapter
/// implements this trait (mapping [`ConfigPatch`] onto `AppConfig` and calling
/// the atomic save path) and passes it to [`Engine::spawn_with_sink`]. The
/// returned error string is surfaced to the user as a notice and must never
/// contain secrets.
pub trait ConfigSink: Send + Sync {
    /// Persists the validated partial configuration change.
    ///
    /// # Errors
    ///
    /// Returns a human-readable, secret-free error description on failure.
    fn save(&self, patch: &ConfigPatch) -> Result<(), String>;
}

/// Single secret-free chat log record passed to a [`LogSink`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EngineLogRecord {
    /// Network profile identifier (or fallback `server-<id>`).
    pub network: String,
    /// Target channel or peer nickname.
    pub target: String,
    /// UTC timestamp in seconds since the Unix epoch.
    pub timestamp_secs: u64,
    /// Formatted plain-text line (RFC 3339 UTC timestamp, nick, content).
    pub line: String,
}

/// Chat-logging hook invoked by the coordinator for chat/action/notice entries.
///
/// `irc-client` intentionally does not depend on `irc-store`; the UI adapter
/// implements this trait (typically over a bounded background writer) and must
/// never block the coordinator thread. Filtering (global/per-network logging
/// toggles) can be implemented in [`LogSink::is_enabled`].
pub trait LogSink: Send + Sync {
    /// Returns whether logging is enabled for the given network and target.
    fn is_enabled(&self, _network: &str, _target: &str) -> bool {
        true
    }

    /// Enqueues a formatted chat log record without blocking.
    fn log(&self, record: &EngineLogRecord);

    /// Returns up to `limit` recent formatted log lines for `network`/`target`,
    /// ordered oldest-first. Returns an empty vector when unavailable.
    fn load_recent(&self, _network: &str, _target: &str, _limit: usize) -> Vec<String> {
        Vec::new()
    }
}

/// Persistence hook for the per-network server-time cursor used by ZNC playback.
///
/// Implementations must keep `store_timestamp_ms` non-blocking; dropping an
/// update is safe because the engine replays from the last durable cursor.
pub trait PlaybackCursorSink: Send + Sync {
    /// Loads the most recent durable cursor, if one exists.
    fn load_timestamp_ms(&self, network: &str) -> Option<u64>;

    /// Enqueues a monotonic cursor update without blocking the engine thread.
    fn store_timestamp_ms(&self, network: &str, timestamp_ms: u64);
}

/// Channel export persistence hook invoked by `Command::ExportChannel`.
///
/// `irc-client` does not touch the filesystem; the UI adapter formats and
/// writes the content to `data_dir/exports/` and returns the saved path.
pub trait ExportSink: Send + Sync {
    /// Writes `content` for `format`/`network`/`target` and returns the path.
    ///
    /// # Errors
    ///
    /// Returns a human-readable, secret-free error description on failure.
    fn export(
        &self,
        format: ExportFormat,
        network: &str,
        target: &str,
        content: &str,
    ) -> Result<String, String>;
}

/// Optional persistence, logging, and export hooks passed to [`Engine::spawn_with_hooks`].
#[derive(Default)]
pub struct EngineHooks {
    /// Optional configuration persistence sink.
    pub config_sink: Option<Arc<dyn ConfigSink>>,
    /// Optional chat log sink.
    pub log_sink: Option<Arc<dyn LogSink>>,
    /// Optional durable cursor sink for ZNC playback.
    pub playback_cursor_sink: Option<Arc<dyn PlaybackCursorSink>>,
    /// Optional channel export sink.
    pub export_sink: Option<Arc<dyn ExportSink>>,
}

impl fmt::Debug for EngineHooks {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("EngineHooks")
            .field("config_sink", &self.config_sink.is_some())
            .field("log_sink", &self.log_sink.is_some())
            .field("export_sink", &self.export_sink.is_some())
            .finish()
    }
}

impl EngineHooks {
    /// Creates an empty hook set.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Attaches a configuration persistence sink.
    #[must_use]
    pub fn with_config_sink(mut self, sink: Arc<dyn ConfigSink>) -> Self {
        self.config_sink = Some(sink);
        self
    }

    /// Attaches a chat log sink.
    #[must_use]
    pub fn with_log_sink(mut self, sink: Arc<dyn LogSink>) -> Self {
        self.log_sink = Some(sink);
        self
    }

    /// Attaches a durable cursor sink for ZNC playback.
    #[must_use]
    pub fn with_playback_cursor_sink(mut self, sink: Arc<dyn PlaybackCursorSink>) -> Self {
        self.playback_cursor_sink = Some(sink);
        self
    }

    /// Attaches a channel export sink.
    #[must_use]
    pub fn with_export_sink(mut self, sink: Arc<dyn ExportSink>) -> Self {
        self.export_sink = Some(sink);
        self
    }
}

/// Handle to the engine coordinator thread.
///
/// The coordinator owns all per-server network state. Callers interact with it
/// exclusively through typed [`Command`] values and batched [`EventBatch`]
/// deliveries.
#[derive(Debug)]
pub struct Engine {
    tx_cmd: SyncSender<Command>,
    rx_events: Receiver<EventBatch>,
    join_handle: Option<JoinHandle<()>>,
}

impl Engine {
    /// Spawns the coordinator thread for the given engine tuning and server list.
    pub fn spawn(config: EngineConfig, servers: Vec<EngineServerConfig>) -> io::Result<Self> {
        Self::spawn_with_hooks(config, servers, EngineHooks::default())
    }

    /// Spawns the coordinator thread with a persistence hook for `UpdateConfig`.
    pub fn spawn_with_sink(
        config: EngineConfig,
        servers: Vec<EngineServerConfig>,
        sink: Arc<dyn ConfigSink>,
    ) -> io::Result<Self> {
        Self::spawn_with_hooks(
            config,
            servers,
            EngineHooks::default().with_config_sink(sink),
        )
    }

    /// Spawns the coordinator thread with optional config, logging, and export hooks.
    pub fn spawn_with_hooks(
        config: EngineConfig,
        servers: Vec<EngineServerConfig>,
        hooks: EngineHooks,
    ) -> io::Result<Self> {
        Self::spawn_internal(config, servers, hooks)
    }

    fn spawn_internal(
        config: EngineConfig,
        servers: Vec<EngineServerConfig>,
        hooks: EngineHooks,
    ) -> io::Result<Self> {
        let (tx_cmd, rx_cmd) = mpsc::sync_channel::<Command>(COMMAND_QUEUE_CAPACITY.max(1));
        let (tx_events, rx_events) = mpsc::sync_channel::<EventBatch>(EVENT_QUEUE_CAPACITY.max(1));

        let log_sink = hooks.log_sink.clone();
        let playback_cursor_sink = hooks.playback_cursor_sink.clone();
        let slots = servers
            .into_iter()
            .map(|server_cfg| {
                ServerSlot::new(
                    server_cfg,
                    &config,
                    log_sink.clone(),
                    playback_cursor_sink.clone(),
                )
            })
            .collect();

        let handle = thread::Builder::new()
            .name("zirc-engine".to_owned())
            .spawn(move || run_coordinator(config, slots, rx_cmd, tx_events, hooks))?;

        Ok(Self {
            tx_cmd,
            rx_events,
            join_handle: Some(handle),
        })
    }

    /// Attempts to enqueue a command without blocking the caller.
    pub fn try_send(&self, command: Command) -> Result<(), TrySendError<Command>> {
        self.tx_cmd.try_send(command)
    }

    /// Enqueues a command, waiting for capacity if the command channel is full.
    pub fn send(&self, command: Command) -> Result<(), mpsc::SendError<Command>> {
        self.tx_cmd.send(command)
    }

    /// Returns the bounded command sender handle.
    #[must_use]
    pub fn command_sender(&self) -> &SyncSender<Command> {
        &self.tx_cmd
    }

    /// Returns the bounded event-batch receiver handle.
    #[must_use]
    pub fn events(&self) -> &Receiver<EventBatch> {
        &self.rx_events
    }

    /// Alias for [`Engine::events`].
    #[must_use]
    pub fn event_receiver(&self) -> &Receiver<EventBatch> {
        &self.rx_events
    }

    /// Requests a graceful shutdown and joins the coordinator thread.
    pub fn shutdown(mut self) {
        let _ = self.tx_cmd.send(Command::Shutdown);
        if let Some(handle) = self.join_handle.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for Engine {
    fn drop(&mut self) {
        if let Some(handle) = self.join_handle.take() {
            let _ = self.tx_cmd.try_send(Command::Shutdown);
            let _ = handle.join();
        }
    }
}

/// Message parsed from a `chathistory` `BATCH`, materialized on `BATCH -ref`.
struct PendingHistoryMessage {
    channel_id: ChannelId,
    sender: String,
    sender_key: NickKey,
    text: String,
    kind: MessageKind,
    server_msgid: Option<String>,
    timestamp_ms: u64,
    reply_to: Option<String>,
}

/// In-flight remote `CHATHISTORY` request waiting for its `chathistory` batch.
#[derive(Debug, Clone, Copy)]
struct PendingHistoryRequest {
    /// Requested page size (used to derive `has_more_before`).
    limit: usize,
}

/// Long message handling strategy applied by the coordinator.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum LongMessageMode {
    /// Split long messages into multiple `PRIVMSG` lines (default).
    #[default]
    AutoSplit,
    /// Reject messages that exceed the available payload budget.
    Block,
}

fn parse_long_message_mode(value: &str) -> Option<LongMessageMode> {
    match value.trim().to_ascii_lowercase().as_str() {
        "block" => Some(LongMessageMode::Block),
        "auto-split" => Some(LongMessageMode::AutoSplit),
        _ => None,
    }
}

/// Runtime-applied subset of settings updated through `Command::UpdateConfig`.
#[derive(Debug, Clone)]
struct RuntimeOptions {
    ignored: Vec<String>,
    highlights: Vec<String>,
    caps: CapToggles,
    send_typing: bool,
    long_message_mode: LongMessageMode,
}

impl Default for RuntimeOptions {
    fn default() -> Self {
        Self {
            ignored: Vec::new(),
            highlights: Vec::new(),
            caps: CapToggles::default(),
            send_typing: true,
            long_message_mode: LongMessageMode::AutoSplit,
        }
    }
}

impl RuntimeOptions {
    #[cfg(test)]
    fn is_ignored(&self, nick: &str) -> bool {
        self.is_ignored_with(nick, CaseMapping::Rfc1459)
    }

    fn is_ignored_with(&self, nick: &str, mapping: CaseMapping) -> bool {
        let key = NickKey::normalize(nick, mapping);
        let key = key.as_str();
        self.ignored.iter().any(|pattern| {
            if let Some(prefix) = pattern.strip_suffix('*') {
                key.starts_with(prefix)
            } else {
                key == pattern
            }
        })
    }

    fn is_highlighted(&self, text: &str) -> bool {
        let lower = text.to_lowercase();
        self.highlights.iter().any(|keyword| {
            let needle = keyword.trim().to_lowercase();
            !needle.is_empty() && lower.contains(&needle)
        })
    }
}

fn normalize_ignored(entries: &[String]) -> Vec<String> {
    normalize_ignored_with(entries, CaseMapping::Rfc1459)
}

fn normalize_ignored_with(entries: &[String], mapping: CaseMapping) -> Vec<String> {
    let mut normalized: Vec<String> = entries
        .iter()
        .filter_map(|entry| normalize_ignore_entry(entry, mapping))
        .collect();
    normalized.sort();
    normalized.dedup();
    normalized
}

fn normalize_ignore_entry(entry: &str, mapping: CaseMapping) -> Option<String> {
    let trimmed = entry.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Some(prefix) = trimmed.strip_suffix('*') {
        let prefix = prefix.trim();
        if prefix.is_empty() {
            return Some("*".to_owned());
        }
        return Some(format!("{}*", NickKey::normalize(prefix, mapping).as_str()));
    }
    Some(NickKey::normalize(trimmed, mapping).as_str().to_owned())
}

fn format_ignored_list(entries: &[String]) -> String {
    if entries.is_empty() {
        "Ignore list is empty.".to_owned()
    } else {
        format!("Ignored users: {}", entries.join(", "))
    }
}

/// Accumulated WHOIS reply fields for one target until numeric `318`.
#[derive(Debug, Clone)]
struct WhoisAccum {
    key: NickKey,
    nick: String,
    user: Option<String>,
    host: Option<String>,
    realname: Option<String>,
    server: Option<String>,
    server_info: Option<String>,
    idle_secs: Option<u64>,
    away: Option<String>,
    operator: bool,
}

impl WhoisAccum {
    fn new(key: NickKey, nick: String) -> Self {
        Self {
            key,
            nick,
            user: None,
            host: None,
            realname: None,
            server: None,
            server_info: None,
            idle_secs: None,
            away: None,
            operator: false,
        }
    }
}

/// Outgoing message awaiting an `echo-message` confirmation or error reply.
#[derive(Debug, Clone)]
struct PendingDelivery {
    channel_id: ChannelId,
    target: String,
    wire_text: String,
    msg_id: MsgId,
    sent_at: Instant,
}

/// In-flight `LIST` accumulation for one server until `323 RPL_LISTEND` or timeout.
struct PendingChannelList {
    /// New or updated entries not yet streamed to the UI.
    dirty: Vec<ChannelListEntry>,
    truncated: bool,
    started_at: Instant,
    last_entry_at: Instant,
    last_flush_at: Instant,
    is_background: bool,
}

struct ServerSlot {
    id: ServerId,
    config: EngineServerConfig,
    runtime: RuntimeOptions,
    network: NetworkState,
    session: Option<SessionIo>,
    cap: CapNegotiator,
    pending_deliveries: Vec<PendingDelivery>,
    /// Delivery state learned after the initial `MessagesAppended` was emitted,
    /// applied when messages are re-emitted from scrollback history windows.
    delivery_updates: BTreeMap<(ChannelId, MsgId), (DeliveryState, Option<String>)>,
    sasl: Option<SaslClient>,
    watchdog: Option<PingWatchdog>,
    backoff: ReconnectBackoff,
    limiter: RateLimiter,
    theme: ThemeId,
    scrollbacks: BTreeMap<ChannelId, ScrollbackBuffer>,
    next_msg_ids: BTreeMap<ChannelId, u64>,
    next_channel_id: u64,
    active_channel: Option<ChannelId>,
    names_accum: BTreeMap<ChannelId, BTreeMap<NickKey, ChannelMember>>,
    whois: Option<WhoisAccum>,
    history_batches: BTreeMap<String, Vec<PendingHistoryMessage>>,
    pending_history: BTreeMap<ChannelId, PendingHistoryRequest>,
    typer_snapshots: BTreeMap<ChannelId, Vec<String>>,
    /// Channels/DMs pinned in the favorites sidebar section (runtime state; persistence pending TASK-09.03).
    favorites: BTreeSet<ChannelId>,
    /// Channels/DMs muted for notifications (runtime state; consumed by TASK-10.03).
    muted: BTreeSet<ChannelId>,
    /// Last measured keep-alive round-trip time (surfaced via `ServerNetworkStatus`).
    last_rtt_ms: Option<u64>,
    connected_at: Option<Instant>,
    pending_ping_token: Option<String>,
    ping_sent_at: Option<Instant>,
    reconnect_at: Option<Instant>,
    connect_attempt: u32,
    alt_nick_index: usize,
    cap_ls_done: bool,
    cap_finished: bool,
    sasl_started: bool,
    sasl_in_progress: bool,
    pending_close_at: Option<Instant>,
    current_nick: String,
    /// Deferred `ServerStateChanged(Registered)` published after the initial
    /// greeting/ISUPPORT status entries (or dropped if the state changes).
    deferred_registered: Option<(ConnectionState, Instant)>,
    /// Optional non-blocking chat logging hook shared across all servers.
    log_sink: Option<Arc<dyn LogSink>>,
    /// Optional non-blocking durable cursor storage shared across all servers.
    playback_cursor_sink: Option<Arc<dyn PlaybackCursorSink>>,
    /// Latest server-time timestamp seen for the ZNC playback cursor.
    playback_cursor_ms: u64,
    /// Whether playback was successfully queued for the current connection.
    playback_requested: bool,
    hydrated_logs: HashSet<ChannelId>,
    /// Last time a `/list` request was sent, used to throttle repeated requests.
    last_list_at: Option<Instant>,
    /// Accumulated `RPL_LIST` entries while a `LIST` request is in flight.
    pending_list: Option<PendingChannelList>,
    /// Persistent per-server channel list cache (lowercase name -> entry) for
    /// instant browsing and incremental upserts across refreshes.
    channel_list_cache: BTreeMap<String, ChannelListEntry>,
}

impl ServerSlot {
    fn new(
        config: EngineServerConfig,
        engine_config: &EngineConfig,
        log_sink: Option<Arc<dyn LogSink>>,
        playback_cursor_sink: Option<Arc<dyn PlaybackCursorSink>>,
    ) -> Self {
        let id = config.server_id;
        let current_nick = config.nick.clone();
        let network_label = config
            .profile_id
            .clone()
            .filter(|profile_id| !profile_id.trim().is_empty())
            .unwrap_or_else(|| format!("server-{}", id.0));
        let playback_cursor_ms = playback_cursor_sink
            .as_ref()
            .and_then(|sink| sink.load_timestamp_ms(&network_label))
            .unwrap_or(0);
        Self {
            id,
            config,
            log_sink,
            playback_cursor_sink,
            playback_cursor_ms,
            playback_requested: false,
            hydrated_logs: HashSet::new(),
            runtime: RuntimeOptions::default(),
            network: NetworkState::new(id),
            session: None,
            cap: CapNegotiator::default(),
            pending_deliveries: Vec::new(),
            delivery_updates: BTreeMap::new(),
            sasl: None,
            watchdog: None,
            backoff: ReconnectBackoff::new(u64::from(id.0)),
            limiter: new_rate_limiter(engine_config),
            theme: engine_config.theme,
            scrollbacks: BTreeMap::new(),
            next_msg_ids: BTreeMap::new(),
            next_channel_id: 1,
            active_channel: None,
            names_accum: BTreeMap::new(),
            whois: None,
            history_batches: BTreeMap::new(),
            pending_history: BTreeMap::new(),
            typer_snapshots: BTreeMap::new(),
            last_list_at: None,
            pending_list: None,
            channel_list_cache: BTreeMap::new(),
            favorites: BTreeSet::new(),
            muted: BTreeSet::new(),
            last_rtt_ms: None,
            connected_at: None,
            pending_ping_token: None,
            ping_sent_at: None,
            reconnect_at: None,
            connect_attempt: 1,
            alt_nick_index: 0,
            cap_ls_done: false,
            cap_finished: false,
            sasl_started: false,
            sasl_in_progress: false,
            pending_close_at: None,
            current_nick,
            deferred_registered: None,
        }
    }

    fn is_active(&self) -> bool {
        self.session.is_some()
            || matches!(
                self.network.connection,
                ConnectionState::Connecting { .. }
                    | ConnectionState::Negotiating { .. }
                    | ConnectionState::Registered { .. }
            )
    }

    fn network_label(&self) -> String {
        self.config
            .profile_id
            .clone()
            .filter(|id| !id.trim().is_empty())
            .unwrap_or_else(|| format!("server-{}", self.id.0))
    }

    /// Forwards a chat/action/notice message to the optional [`LogSink`].
    fn log_chat_message(&self, channel_id: ChannelId, view: &ChatMessageView) {
        if !matches!(
            view.kind,
            MessageKind::Chat | MessageKind::Action | MessageKind::Notice
        ) {
            return;
        }
        let Some(sink) = &self.log_sink else {
            return;
        };
        let Some(channel) = self.network.channels.get(&channel_id) else {
            return;
        };
        let network = self.network_label();
        let target = channel.name.clone();
        if !sink.is_enabled(&network, &target) {
            return;
        }
        let text = plain_text(&view.spans);
        let line = format_log_line(view.timestamp_ms, &view.sender, view.kind, &text);
        sink.log(&EngineLogRecord {
            network,
            target,
            timestamp_secs: view.timestamp_ms / 1_000,
            line,
        });
    }
}

fn new_rate_limiter(engine_config: &EngineConfig) -> RateLimiter {
    let capacity = engine_config
        .outbound_queue_capacity
        .clamp(1, MAX_QUEUE_CAPACITY);
    RateLimiter::new(ENGINE_RATE_BURST, DEFAULT_REFILL_INTERVAL, capacity)
}

struct EventCollector {
    tx: SyncSender<EventBatch>,
    pending: Vec<Event>,
    opened_at: Option<Instant>,
    window: Duration,
    max_events: usize,
    /// Diagnostics counter for batches dropped because the UI channel was full.
    #[allow(dead_code)]
    dropped_batches: u64,
}

impl EventCollector {
    fn new(tx: SyncSender<EventBatch>, engine_config: &EngineConfig) -> Self {
        let window = if engine_config.event_batch_window.is_zero() {
            DEFAULT_BATCH_WINDOW
        } else {
            engine_config.event_batch_window
        };
        Self {
            tx,
            pending: Vec::new(),
            opened_at: None,
            window,
            max_events: DEFAULT_BATCH_MAX_EVENTS,
            dropped_batches: 0,
        }
    }

    fn push(&mut self, event: Event, now: Instant) {
        if self.opened_at.is_none() {
            self.opened_at = Some(now);
        }
        self.pending.push(event);
        if self.pending.len() >= self.max_events {
            self.flush();
        }
    }

    fn flush_if_due(&mut self, now: Instant) {
        if self.pending.is_empty() {
            return;
        }
        let due = self
            .opened_at
            .is_some_and(|opened| now.saturating_duration_since(opened) >= self.window);
        if due {
            self.flush();
        }
    }

    fn flush(&mut self) {
        if self.pending.is_empty() {
            self.opened_at = None;
            return;
        }
        let events = std::mem::take(&mut self.pending);
        self.opened_at = None;
        let batch = EventBatch { events };
        if self.tx.try_send(batch).is_err() {
            self.dropped_batches = self.dropped_batches.saturating_add(1);
        }
    }
}

/// Single transport stream shared between reader and writer threads with fair
/// hand-off: a waiting writer takes precedence over the reader's next read so
/// outbound lines are never starved by the reader's short poll timeout.
struct FairStream {
    state: Mutex<FairState>,
    ready: Condvar,
}

struct FairState {
    stream: Option<Box<dyn TransportStream>>,
    writer_waiting: usize,
}

impl FairStream {
    fn new(stream: Box<dyn TransportStream>) -> Self {
        Self {
            state: Mutex::new(FairState {
                stream: Some(stream),
                writer_waiting: 0,
            }),
            ready: Condvar::new(),
        }
    }

    fn acquire_read(&self) -> io::Result<Box<dyn TransportStream>> {
        let mut guard = self
            .state
            .lock()
            .map_err(|_| io::Error::other("transport lock poisoned"))?;
        loop {
            if guard.writer_waiting == 0 {
                if let Some(stream) = guard.stream.take() {
                    return Ok(stream);
                }
            }
            guard = self
                .ready
                .wait(guard)
                .map_err(|_| io::Error::other("transport lock poisoned"))?;
        }
    }

    fn acquire_write(&self) -> io::Result<Box<dyn TransportStream>> {
        let mut guard = self
            .state
            .lock()
            .map_err(|_| io::Error::other("transport lock poisoned"))?;
        guard.writer_waiting = guard.writer_waiting.saturating_add(1);
        loop {
            if let Some(stream) = guard.stream.take() {
                guard.writer_waiting = guard.writer_waiting.saturating_sub(1);
                return Ok(stream);
            }
            guard = self
                .ready
                .wait(guard)
                .map_err(|_| io::Error::other("transport lock poisoned"))?;
        }
    }

    fn release(&self, stream: Box<dyn TransportStream>) {
        if let Ok(mut guard) = self.state.lock() {
            guard.stream = Some(stream);
            self.ready.notify_all();
        }
    }
}

/// Reader half of a [`FairStream`].
struct SharedReader(Arc<FairStream>);

impl Read for SharedReader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let mut stream = self.0.acquire_read()?;
        let result = stream.read(buf);
        self.0.release(stream);
        result
    }
}

/// Writer half of a [`FairStream`].
struct SharedWriter(Arc<FairStream>);

impl Write for SharedWriter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let mut stream = self.0.acquire_write()?;
        let result = stream.write(buf);
        self.0.release(stream);
        result
    }

    fn flush(&mut self) -> io::Result<()> {
        let mut stream = self.0.acquire_write()?;
        let result = stream.flush();
        self.0.release(stream);
        result
    }
}

/// TLS connector wrapper exposing the pre-upgrade socket handle so the engine
/// can shorten the read timeout only after the TLS handshake has completed.
struct EngineTlsConnector {
    inner: RustlsConnector,
    last_socket: Mutex<Option<TcpStream>>,
}

impl EngineTlsConnector {
    fn new(accept_self_signed: bool) -> Self {
        let inner = if accept_self_signed {
            RustlsConnector::new_accept_self_signed()
        } else {
            RustlsConnector::new()
        };
        Self {
            inner,
            last_socket: Mutex::new(None),
        }
    }

    fn take_socket(&self) -> Option<TcpStream> {
        self.last_socket
            .lock()
            .ok()
            .and_then(|mut guard| guard.take())
    }
}

impl TlsConnector for EngineTlsConnector {
    fn upgrade(
        &self,
        stream: TcpStream,
        server_name: &str,
    ) -> Result<Box<dyn TransportStream>, ClientError> {
        if let Ok(clone) = stream.try_clone() {
            if let Ok(mut guard) = self.last_socket.lock() {
                *guard = Some(clone);
            }
        }
        self.inner.upgrade(stream, server_name)
    }
}

/// Coordinator-owned configuration persistence and export state.
struct CoordinatorRuntime {
    revision: u64,
    config_sink: Option<Arc<dyn ConfigSink>>,
    log_sink: Option<Arc<dyn LogSink>>,
    playback_cursor_sink: Option<Arc<dyn PlaybackCursorSink>>,
    export_sink: Option<Arc<dyn ExportSink>>,
    /// Whether raw protocol lines are teed into the bounded ring buffer.
    raw_log_enabled: bool,
    /// Bounded diagnostics ring buffer shared by all servers (oldest first).
    raw_log: VecDeque<RawLogEntry>,
}

impl CoordinatorRuntime {
    fn record_raw_line(&mut self, server_id: ServerId, direction: RawLogDirection, line: &str) {
        if !self.raw_log_enabled {
            return;
        }
        let cleaned = sanitize_raw_log_line(line);
        if cleaned.is_empty() {
            return;
        }
        if self.raw_log.len() >= RAW_LOG_CAPACITY {
            self.raw_log.pop_front();
        }
        self.raw_log.push_back(RawLogEntry {
            server_id,
            direction,
            line: cleaned,
            timestamp_ms: unix_millis(),
        });
    }
}

fn unix_millis() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| u64::try_from(duration.as_millis()).unwrap_or(u64::MAX))
        .unwrap_or(0)
}

/// Masks authentication secrets in a raw IRC line before storage.
///
/// `PASS` and `AUTHENTICATE` payloads are always replaced with `[REDACTED]`,
/// preserving any IRCv3 tag block and server prefix.
fn redact_raw_log_secrets(line: &str) -> String {
    let mut cursor = 0usize;
    if line.starts_with('@') {
        if let Some(space) = line.find(' ') {
            cursor = space + 1;
        } else {
            return line.to_owned();
        }
    }
    while line[cursor..].starts_with(':') {
        if let Some(space) = line[cursor..].find(' ') {
            cursor += space + 1;
        } else {
            return line.to_owned();
        }
    }
    let rest = &line[cursor..];
    let token_len = rest.find([' ', '\t']).unwrap_or(rest.len());
    let command = &rest[..token_len];
    if command.eq_ignore_ascii_case("PASS") || command.eq_ignore_ascii_case("AUTHENTICATE") {
        let end = cursor + token_len;
        return format!("{} [REDACTED]", &line[..end]);
    }
    line.to_owned()
}

/// Produces a control-safe, UTF-8-safe, length-limited raw log line.
fn sanitize_raw_log_line(line: &str) -> String {
    let redacted = redact_raw_log_secrets(line);
    let mut truncated = false;
    let mut cut = redacted.len();
    if cut > RAW_LOG_MAX_LINE_BYTES {
        let mut boundary = RAW_LOG_MAX_LINE_BYTES;
        while boundary > 0 && !redacted.is_char_boundary(boundary) {
            boundary -= 1;
        }
        cut = boundary;
        truncated = true;
    }
    let source = &redacted[..cut];
    let mut out = String::with_capacity(source.len() + 8);
    for ch in source.chars() {
        let code = u32::from(ch);
        let is_bidi = matches!(
            ch,
            '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}' | '\u{061C}' | '\u{200E}' | '\u{200F}'
        );
        if ch.is_control() || is_bidi {
            if code <= 0xFF {
                let _ = write!(out, "\\x{:02X}", code);
            } else {
                let _ = write!(out, "\\u{{{:04X}}}", code);
            }
        } else {
            out.push(ch);
        }
    }
    if truncated {
        out.push('…');
    }
    out
}

#[allow(clippy::too_many_arguments)]
fn handle_request_raw_log(
    runtime: &CoordinatorRuntime,
    events: &mut EventCollector,
    request_id: u64,
    server_id: Option<ServerId>,
    direction: Option<RawLogDirection>,
    command: Option<&str>,
    limit: Option<usize>,
    now: Instant,
) {
    if !runtime.raw_log_enabled {
        events.push(
            Event::RawLogLines {
                request_id,
                entries: Vec::new(),
                done: true,
            },
            now,
        );
        return;
    }
    let needle = command
        .map(|value| value.trim().to_ascii_uppercase())
        .filter(|value| !value.is_empty());
    let limit = limit
        .unwrap_or(MAX_RAW_LOG_LIMIT)
        .clamp(1, MAX_RAW_LOG_LIMIT);
    let mut entries: Vec<RawLogEntry> = runtime
        .raw_log
        .iter()
        .filter(|entry| {
            if let Some(server) = server_id {
                if entry.server_id != server {
                    return false;
                }
            }
            if let Some(expected) = direction {
                if entry.direction != expected {
                    return false;
                }
            }
            if let Some(prefix) = &needle {
                let token = raw_log_command_token(&entry.line);
                if !token.to_ascii_uppercase().starts_with(prefix.as_str()) {
                    return false;
                }
            }
            true
        })
        .cloned()
        .collect();
    if entries.len() > limit {
        let drop = entries.len() - limit;
        entries.drain(0..drop);
    }
    events.push(
        Event::RawLogLines {
            request_id,
            entries,
            done: true,
        },
        now,
    );
}

/// Extracts the IRC command token from a raw line, skipping tags and prefix.
fn raw_log_command_token(line: &str) -> &str {
    let mut rest = line;
    if let Some(after_tags) = rest.strip_prefix('@') {
        let Some((_, tail)) = after_tags.split_once(' ') else {
            return "";
        };
        rest = tail;
    }
    while let Some(after_prefix) = rest.strip_prefix(':') {
        let Some((_, tail)) = after_prefix.split_once(' ') else {
            return "";
        };
        rest = tail;
    }
    rest.split_whitespace().next().unwrap_or("")
}

fn run_coordinator(
    engine_config: EngineConfig,
    mut slots: Vec<ServerSlot>,
    rx_cmd: Receiver<Command>,
    tx_events: SyncSender<EventBatch>,
    hooks: EngineHooks,
) {
    let mut events = EventCollector::new(tx_events, &engine_config);
    let tls_connector = EngineTlsConnector::new(engine_config.accept_self_signed_tls);
    let mut runtime = CoordinatorRuntime {
        revision: 0,
        config_sink: hooks.config_sink,
        log_sink: hooks.log_sink,
        playback_cursor_sink: hooks.playback_cursor_sink,
        export_sink: hooks.export_sink,
        raw_log_enabled: engine_config.raw_log,
        raw_log: VecDeque::new(),
    };

    loop {
        let mut exit = false;

        match rx_cmd.recv_timeout(TICK_INTERVAL) {
            Ok(command) => {
                let now = Instant::now();
                if handle_command(
                    &mut slots,
                    &mut events,
                    &engine_config,
                    &tls_connector,
                    &mut runtime,
                    command,
                    now,
                ) {
                    exit = true;
                }
                if !exit {
                    for _ in 0..64 {
                        match rx_cmd.try_recv() {
                            Ok(command) => {
                                let now = Instant::now();
                                if handle_command(
                                    &mut slots,
                                    &mut events,
                                    &engine_config,
                                    &tls_connector,
                                    &mut runtime,
                                    command,
                                    now,
                                ) {
                                    exit = true;
                                    break;
                                }
                            }
                            Err(TryRecvError::Empty) => break,
                            Err(TryRecvError::Disconnected) => {
                                exit = true;
                                break;
                            }
                        }
                    }
                }
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => {
                exit = true;
            }
        }

        if exit {
            shutdown_all_slots(&mut slots);
            events.flush();
            break;
        }

        let now = Instant::now();
        for slot in &mut slots {
            tick_slot(
                slot,
                &mut events,
                &engine_config,
                &tls_connector,
                &mut runtime,
                now,
            );
        }
        events.flush_if_due(now);
    }
}

fn shutdown_all_slots(slots: &mut [ServerSlot]) {
    for slot in slots {
        slot.reconnect_at = None;
        slot.pending_close_at = None;
        teardown_session(slot);
    }
}

#[allow(clippy::too_many_arguments)]
fn handle_command(
    slots: &mut Vec<ServerSlot>,
    events: &mut EventCollector,
    engine_config: &EngineConfig,
    tls_connector: &EngineTlsConnector,
    runtime: &mut CoordinatorRuntime,
    command: Command,
    now: Instant,
) -> bool {
    match command {
        Command::Shutdown => return true,
        Command::ConnectServer { server_id } => {
            let Some(slot) = find_slot(slots, server_id) else {
                push_unknown_server(events, server_id, now);
                return false;
            };
            connect_slot(slot, events, engine_config, tls_connector, now);
        }
        Command::DisconnectServer { server_id, reason } => {
            let Some(slot) = find_slot(slots, server_id) else {
                push_unknown_server(events, server_id, now);
                return false;
            };
            begin_disconnect(slot, events, runtime, reason, now);
        }
        Command::SendMessage {
            server_id,
            channel_id,
            text,
            reply_to,
        } => {
            let Some(slot) = find_slot(slots, server_id) else {
                push_unknown_server(events, server_id, now);
                return false;
            };
            handle_send_message(slot, events, channel_id, &text, reply_to.as_deref(), now);
        }
        Command::SendTyping {
            server_id,
            channel_id,
            state,
        } => {
            let Some(slot) = find_slot(slots, server_id) else {
                push_unknown_server(events, server_id, now);
                return false;
            };
            handle_send_typing(slot, events, channel_id, state, now);
        }
        Command::SendReaction {
            server_id,
            channel_id,
            target_msgid,
            emoji,
        } => {
            let Some(slot) = find_slot(slots, server_id) else {
                push_unknown_server(events, server_id, now);
                return false;
            };
            handle_send_reaction(slot, events, channel_id, &target_msgid, &emoji, now);
        }
        Command::ExecuteSlashCommand {
            server_id,
            channel_id,
            raw_input,
        } => {
            let Some(slot) = find_slot(slots, server_id) else {
                push_unknown_server(events, server_id, now);
                return false;
            };
            let ignored_update =
                handle_slash_command(slot, events, runtime, channel_id, &raw_input, now);
            if let Some(ignored) = ignored_update {
                let patch = ConfigPatch {
                    messages: Some(MessagesPatch {
                        ignored: Some(ignored),
                        ..MessagesPatch::default()
                    }),
                    ..ConfigPatch::default()
                };
                handle_update_config(slots, events, runtime, &patch, now);
            }
        }
        Command::JoinChannel {
            server_id,
            name,
            key,
        } => {
            let Some(slot) = find_slot(slots, server_id) else {
                push_unknown_server(events, server_id, now);
                return false;
            };
            handle_join_channel(slot, events, &name, key.as_deref(), now);
        }
        Command::ListChannels { server_id, filter } => {
            let Some(slot) = find_slot(slots, server_id) else {
                push_unknown_server(events, server_id, now);
                return false;
            };
            handle_list_request(slot, events, filter.as_deref(), now);
        }
        Command::PartChannel {
            server_id,
            channel_id,
            reason,
        } => {
            let Some(slot) = find_slot(slots, server_id) else {
                push_unknown_server(events, server_id, now);
                return false;
            };
            handle_part_channel(slot, events, Some(channel_id), reason.as_deref(), now);
        }
        Command::RequestHistoryWindow {
            server_id,
            channel_id,
            anchor,
            limit,
        } => {
            let Some(slot) = find_slot(slots, server_id) else {
                push_unknown_server(events, server_id, now);
                return false;
            };
            handle_history_window(slot, events, channel_id, anchor, limit, now);
        }
        Command::OpenThread {
            request_id,
            server_id,
            channel_id,
            msg_id,
        } => {
            let Some(slot) = find_slot(slots, server_id) else {
                push_unknown_server(events, server_id, now);
                return false;
            };
            handle_open_thread(slot, events, request_id, channel_id, msg_id, now);
        }
        Command::SearchChannel {
            request_id,
            server_id,
            channel_id,
            scope,
            query,
            limit,
        } => {
            if scope != SearchScope::All && find_slot(slots, server_id).is_none() {
                push_unknown_server(events, server_id, now);
                return false;
            }
            handle_search_channel(
                slots, events, request_id, server_id, channel_id, scope, &query, limit, now,
            );
        }
        Command::QuickSwitchQuery { query, limit } => {
            handle_quick_switch(slots, events, &query, limit, now);
        }
        Command::MarkRead {
            server_id,
            channel_id,
            up_to,
        } => {
            let Some(slot) = find_slot(slots, server_id) else {
                push_unknown_server(events, server_id, now);
                return false;
            };
            handle_mark_read(slot, events, channel_id, up_to, now);
        }
        Command::ToggleFavorite {
            server_id,
            channel_id,
            favorite,
        } => {
            let Some(slot) = find_slot(slots, server_id) else {
                push_unknown_server(events, server_id, now);
                return false;
            };
            handle_toggle_favorite(slot, events, channel_id, favorite, now);
        }
        Command::ToggleMute {
            server_id,
            channel_id,
            muted,
        } => {
            let Some(slot) = find_slot(slots, server_id) else {
                push_unknown_server(events, server_id, now);
                return false;
            };
            handle_toggle_mute(slot, events, channel_id, muted, now);
        }
        Command::SetActiveChannel {
            server_id,
            channel_id,
        } => {
            let Some(slot) = find_slot(slots, server_id) else {
                push_unknown_server(events, server_id, now);
                return false;
            };
            handle_set_active_channel(slot, events, channel_id, now);
        }
        Command::UpdateConfig { patch } => {
            handle_update_config(slots, events, runtime, &patch, now);
        }
        Command::SaveServer { server_id, patch } => {
            if let Some(connect_id) = handle_save_server(
                slots,
                events,
                runtime,
                engine_config,
                server_id,
                &patch,
                now,
            ) {
                if let Some(slot) = find_slot(slots, connect_id) {
                    connect_slot(slot, events, engine_config, tls_connector, now);
                }
            }
        }
        Command::ExportChannel {
            server_id,
            channel_id,
            format,
        } => {
            handle_export_channel(slots, events, runtime, server_id, channel_id, format, now);
        }
        Command::ClearHistory => {
            handle_clear_history(slots, events, now);
        }
        Command::RequestRawLog {
            request_id,
            server_id,
            direction,
            command,
            limit,
        } => {
            handle_request_raw_log(
                runtime,
                events,
                request_id,
                server_id,
                direction,
                command.as_deref(),
                limit,
                now,
            );
        }
        Command::ResyncUi => {
            handle_resync_ui(slots, events, now);
        }
    }
    false
}

fn connect_slot(
    slot: &mut ServerSlot,
    events: &mut EventCollector,
    engine_config: &EngineConfig,
    tls_connector: &EngineTlsConnector,
    now: Instant,
) {
    if slot.is_active() {
        return;
    }
    if slot.session.is_some() {
        teardown_session(slot);
    }
    slot.backoff.reset();
    slot.reconnect_at = None;
    slot.connect_attempt = 1;
    slot.alt_nick_index = 0;
    slot.pending_close_at = None;
    ensure_status_buffer(slot, events, now);
    begin_connect(slot, events, engine_config, tls_connector, now);
}

fn handle_save_server(
    slots: &mut Vec<ServerSlot>,
    events: &mut EventCollector,
    runtime: &mut CoordinatorRuntime,
    engine_config: &EngineConfig,
    server_id: Option<ServerId>,
    patch: &ServerPatch,
    now: Instant,
) -> Option<ServerId> {
    if let Err(message) = patch.validate() {
        push_simple_notice(
            events,
            server_id,
            NoticeSeverity::Warning,
            "Invalid settings",
            &message,
            now,
        );
        return None;
    }
    let config_patch = ConfigPatch {
        servers: vec![patch.clone()],
        ..ConfigPatch::default()
    };
    if let Some(sink) = &runtime.config_sink {
        if let Err(message) = sink.save(&config_patch) {
            push_simple_notice(
                events,
                server_id,
                NoticeSeverity::Error,
                "Could not save settings",
                &message,
                now,
            );
            return None;
        }
    }

    let existing_index = server_id
        .and_then(|id| slots.iter().position(|slot| slot.id == id))
        .or_else(|| {
            slots
                .iter()
                .position(|slot| slot.config.profile_id.as_deref() == Some(patch.id.as_str()))
        });

    let (index, created, updated_config) = match existing_index {
        Some(index) => {
            let mut updated = slots[index].config.clone();
            if let Err(message) = updated.apply_patch(patch) {
                push_simple_notice(
                    events,
                    Some(slots[index].id),
                    NoticeSeverity::Warning,
                    "Invalid settings",
                    &message,
                    now,
                );
                return None;
            }
            (index, false, updated)
        }
        None => {
            let next_id = slots
                .iter()
                .map(|slot| slot.id.0)
                .max()
                .unwrap_or(0)
                .saturating_add(1);
            let server_id = ServerId(next_id);
            let updated = match EngineServerConfig::from_patch(server_id, patch) {
                Ok(config) => config,
                Err(message) => {
                    push_simple_notice(
                        events,
                        Some(server_id),
                        NoticeSeverity::Warning,
                        "Invalid settings",
                        &message,
                        now,
                    );
                    return None;
                }
            };
            let slot = ServerSlot::new(
                updated.clone(),
                engine_config,
                runtime.log_sink.clone(),
                runtime.playback_cursor_sink.clone(),
            );
            slots.push(slot);
            (slots.len() - 1, true, updated)
        }
    };

    let profile = updated_config.to_ui_profile();
    let connect_id = profile.server_id;
    let should_connect = updated_config.autoconnect && !slots[index].is_active();
    slots[index].config = updated_config;

    if created {
        events.push(Event::ServerProfileUpdated { profile }, now);
        events.push(
            Event::ServerStateChanged {
                server_id: connect_id,
                state: ConnectionState::Disconnected { reason: None },
            },
            now,
        );
        events.push(
            Event::ChannelListUpdated {
                server_id: connect_id,
                channels: Vec::new(),
            },
            now,
        );
    } else {
        events.push(Event::ServerProfileUpdated { profile }, now);
    }

    runtime.revision = runtime.revision.saturating_add(1);
    events.push(
        Event::ConfigUpdated {
            revision: runtime.revision,
        },
        now,
    );
    if should_connect {
        Some(connect_id)
    } else {
        None
    }
}

fn handle_export_channel(
    slots: &[ServerSlot],
    events: &mut EventCollector,
    runtime: &CoordinatorRuntime,
    server_id: ServerId,
    channel_id: ChannelId,
    format: ExportFormat,
    now: Instant,
) {
    let Some(slot) = slots.iter().find(|slot| slot.id == server_id) else {
        push_unknown_server(events, server_id, now);
        return;
    };
    let Some(channel_name) = slot
        .network
        .channels
        .get(&channel_id)
        .map(|channel| channel.name.clone())
    else {
        push_simple_notice(
            events,
            Some(server_id),
            NoticeSeverity::Warning,
            "Unknown channel",
            "Cannot export an unknown channel.",
            now,
        );
        return;
    };
    let messages: Vec<ChatMessageView> = slot
        .scrollbacks
        .get(&channel_id)
        .map(|buffer| buffer.iter().cloned().collect())
        .unwrap_or_default();
    let content = match format {
        ExportFormat::Txt => export_txt(&messages),
        ExportFormat::Json => export_json(&messages),
        ExportFormat::Markdown => export_markdown(&messages, Some(&channel_name)),
    };
    let Some(sink) = &runtime.export_sink else {
        push_simple_notice(
            events,
            Some(server_id),
            NoticeSeverity::Warning,
            "Export unavailable",
            "No export destination is configured for this session.",
            now,
        );
        return;
    };
    let network = slot.network_label();
    match sink.export(format, &network, &channel_name, &content) {
        Ok(path) => {
            let noun = if messages.len() == 1 {
                "message"
            } else {
                "messages"
            };
            push_simple_notice(
                events,
                Some(server_id),
                NoticeSeverity::Info,
                "Channel exported",
                &format!("Exported {} {noun} to {path}", messages.len()),
                now,
            );
        }
        Err(message) => push_simple_notice(
            events,
            Some(server_id),
            NoticeSeverity::Error,
            "Could not export channel",
            &message,
            now,
        ),
    }
}

fn handle_clear_history(slots: &mut [ServerSlot], events: &mut EventCollector, now: Instant) {
    for slot in slots.iter_mut() {
        slot.scrollbacks.clear();
    }
    events.push(
        Event::UserFriendlyNotice {
            server_id: None,
            severity: NoticeSeverity::Info,
            title: "History cleared".to_owned(),
            body: "Local scrollback buffers were cleared.".to_owned(),
            action: None,
            notice_code: Some("history_cleared".to_owned()),
        },
        now,
    );
}

fn handle_update_config(
    slots: &mut [ServerSlot],
    events: &mut EventCollector,
    runtime: &mut CoordinatorRuntime,
    patch: &ConfigPatch,
    now: Instant,
) {
    if let Err(message) = patch.validate() {
        push_simple_notice(
            events,
            None,
            NoticeSeverity::Warning,
            "Invalid settings",
            &message,
            now,
        );
        return;
    }
    if let Some(sink) = &runtime.config_sink {
        if let Err(message) = sink.save(patch) {
            push_simple_notice(
                events,
                None,
                NoticeSeverity::Error,
                "Could not save settings",
                &message,
                now,
            );
            return;
        }
    }
    apply_runtime_patch(slots, patch);
    if let Some(advanced) = &patch.advanced {
        if let Some(enabled) = advanced.raw_log {
            runtime.raw_log_enabled = enabled;
            if !enabled {
                runtime.raw_log.clear();
            }
        }
    }
    runtime.revision = runtime.revision.saturating_add(1);
    events.push(
        Event::ConfigUpdated {
            revision: runtime.revision,
        },
        now,
    );
}

fn theme_id_for(theme: &str) -> ThemeId {
    match theme.trim().to_ascii_lowercase().as_str() {
        "light" => ThemeId::CleanLight,
        "slate" => ThemeId::SoftSlate,
        "high-contrast" | "highcontrast" => ThemeId::HighContrast,
        // "dark" and unresolved "system" fall back to the default dark palette.
        _ => ThemeId::ModernDark,
    }
}

fn apply_runtime_patch(slots: &mut [ServerSlot], patch: &ConfigPatch) {
    if !patch.servers.is_empty() {
        for server_patch in &patch.servers {
            for slot in slots.iter_mut() {
                if slot.config.profile_id.as_deref() == Some(server_patch.id.as_str()) {
                    let _ = slot.config.apply_patch(server_patch);
                }
            }
        }
    }
    if let Some(appearance) = &patch.appearance {
        if let Some(theme) = &appearance.theme {
            let theme_id = theme_id_for(theme);
            for slot in slots.iter_mut() {
                slot.theme = theme_id;
            }
        }
    }
    if let Some(messages) = &patch.messages {
        if let Some(ignored) = &messages.ignored {
            let normalized = normalize_ignored(ignored);
            for slot in slots.iter_mut() {
                slot.runtime.ignored = normalized.clone();
            }
        }
        if let Some(highlights) = &messages.highlights {
            let highlights = highlights.clone();
            for slot in slots.iter_mut() {
                slot.runtime.highlights = highlights.clone();
            }
        }
        if let Some(caps) = &messages.caps {
            for slot in slots.iter_mut() {
                slot.runtime.caps.apply_patch(caps);
            }
        }
        if let Some(mode) = &messages.long_message_mode {
            if let Some(parsed) = parse_long_message_mode(mode) {
                for slot in slots.iter_mut() {
                    slot.runtime.long_message_mode = parsed;
                }
            }
        }
    }
    if let Some(privacy) = &patch.privacy {
        if let Some(send_typing) = privacy.send_typing {
            for slot in slots.iter_mut() {
                slot.runtime.send_typing = send_typing;
            }
        }
    }
}

fn find_slot(slots: &mut [ServerSlot], server_id: ServerId) -> Option<&mut ServerSlot> {
    slots.iter_mut().find(|slot| slot.id == server_id)
}

fn begin_disconnect(
    slot: &mut ServerSlot,
    events: &mut EventCollector,
    runtime: &mut CoordinatorRuntime,
    reason: Option<String>,
    now: Instant,
) {
    slot.reconnect_at = None;
    slot.backoff.reset();
    slot.connect_attempt = 1;
    slot.pending_ping_token = None;
    slot.ping_sent_at = None;
    if let Some(session) = &slot.session {
        let line = match reason.as_deref() {
            Some(text) if !text.is_empty() => {
                format!("QUIT :{}", sanitize_line_fragment(text))
            }
            _ => "QUIT".to_owned(),
        };
        if session
            .try_send(SessionCommand::SendLine(line.clone()))
            .is_ok()
        {
            runtime.record_raw_line(slot.id, RawLogDirection::Out, &line);
        }
        slot.pending_close_at = Some(now + USER_QUIT_GRACE);
    }
    set_connection_state(
        slot,
        events,
        now,
        ConnectionState::Disconnected {
            reason: Some(DisconnectReason::UserRequested),
        },
    );
    let text = match reason.as_deref() {
        Some(text) if !text.is_empty() => format!("Disconnected by user: {text}"),
        _ => "Disconnected by user.".to_owned(),
    };
    push_status_message(slot, events, &text, now);
}

fn handle_send_typing(
    slot: &mut ServerSlot,
    events: &mut EventCollector,
    channel_id: ChannelId,
    state: TypingState,
    now: Instant,
) {
    if is_status_channel_id(channel_id) {
        return;
    }
    let Some(target) = slot
        .network
        .channels
        .get(&channel_id)
        .map(|channel| channel.name.clone())
    else {
        push_simple_notice(
            events,
            Some(slot.id),
            NoticeSeverity::Warning,
            "Unknown channel",
            "Cannot send a typing notification for an unknown channel.",
            now,
        );
        return;
    };
    if !slot.runtime.send_typing {
        return;
    }
    if !is_registered(slot) || !slot.cap.is_enabled("typing") {
        return;
    }
    if validate_wire_token(&target).is_err() {
        return;
    }
    let state_str = match state {
        TypingState::Active => "active",
        TypingState::Paused => "paused",
        TypingState::Done => "done",
    };
    let line = format!("@+typing={state_str} TAGMSG {target}");
    let _ = try_enqueue_line(slot, events, &line, now);
}

fn handle_send_reaction(
    slot: &mut ServerSlot,
    events: &mut EventCollector,
    channel_id: ChannelId,
    target_msgid: &str,
    emoji: &str,
    now: Instant,
) {
    if is_status_channel_id(channel_id) {
        return;
    }
    let Some(target) = slot
        .network
        .channels
        .get(&channel_id)
        .map(|channel| channel.name.clone())
    else {
        push_simple_notice(
            events,
            Some(slot.id),
            NoticeSeverity::Warning,
            "Unknown channel",
            "Cannot send a reaction to an unknown channel.",
            now,
        );
        return;
    };
    if validate_wire_token(target_msgid).is_err()
        || validate_wire_token(emoji).is_err()
        || emoji.is_empty()
    {
        push_simple_notice(
            events,
            Some(slot.id),
            NoticeSeverity::Warning,
            "Invalid reaction",
            "The reaction contains characters that cannot be sent over IRC.",
            now,
        );
        return;
    }
    if !is_registered(slot) || !slot.cap.is_enabled("draft/react") {
        push_simple_notice(
            events,
            Some(slot.id),
            NoticeSeverity::Warning,
            "Reactions unavailable",
            "This server does not support draft/react reactions.",
            now,
        );
        return;
    }
    let mapping = slot.network.isupport.casemapping;
    let own_key = NickKey::normalize(&slot.current_nick, mapping);
    let Some(channel) = slot.network.channels.get_mut(&channel_id) else {
        return;
    };
    let (count, reacted_by_me) =
        channel.toggle_reaction(target_msgid, emoji, own_key.clone(), &own_key);
    events.push(
        Event::ReactionUpdated {
            server_id: slot.id,
            channel_id,
            target_msgid: target_msgid.to_owned(),
            emoji: emoji.to_owned(),
            count,
            reacted_by_me,
        },
        now,
    );
    let line = format!(
        "@+draft/react={};+draft/reply={} TAGMSG {target}",
        escape_tag_value(emoji),
        escape_tag_value(target_msgid)
    );
    let _ = try_enqueue_line(slot, events, &line, now);
}

fn push_unknown_server(events: &mut EventCollector, server_id: ServerId, now: Instant) {
    events.push(
        Event::UserFriendlyNotice {
            server_id: Some(server_id),
            severity: NoticeSeverity::Warning,
            title: "Unknown server".to_owned(),
            body: format!(
                "No server configuration is registered for server id {}.",
                server_id.0
            ),
            action: None,
            notice_code: Some("unknown_server".to_owned()),
        },
        now,
    );
}

#[allow(clippy::too_many_arguments)]
fn tick_slot(
    slot: &mut ServerSlot,
    events: &mut EventCollector,
    engine_config: &EngineConfig,
    tls_connector: &EngineTlsConnector,
    runtime: &mut CoordinatorRuntime,
    now: Instant,
) {
    if let Some(close_at) = slot.pending_close_at {
        drain_session_events(slot);
        if now >= close_at {
            slot.pending_close_at = None;
            teardown_session(slot);
        }
        return;
    }

    if let Some(retry_at) = slot.reconnect_at {
        if now >= retry_at {
            slot.reconnect_at = None;
            begin_connect(slot, events, engine_config, tls_connector, now);
        }
    }

    if slot.session.is_some() {
        let mut buffered = Vec::new();
        if let Some(session) = &slot.session {
            while let Ok(item) = session.events().try_recv() {
                buffered.push(item);
                if buffered.len() >= 256 {
                    break;
                }
            }
        }
        for item in buffered {
            match item {
                SessionEvent::LineReceived(line) => {
                    if matches!(
                        slot.network.connection,
                        ConnectionState::Disconnected { .. }
                    ) {
                        continue;
                    }
                    runtime.record_raw_line(
                        slot.id,
                        RawLogDirection::In,
                        &String::from_utf8_lossy(&line),
                    );
                    handle_line(slot, events, &line, now);
                }
                SessionEvent::Closed(reason) => {
                    let disconnect = match reason {
                        Some(message) => {
                            DisconnectReason::NetworkError(sanitize_remote_text(&message))
                        }
                        None => {
                            DisconnectReason::ServerClosed("Server closed connection".to_owned())
                        }
                    };
                    handle_connection_loss(slot, events, now, disconnect);
                    break;
                }
            }
            if slot.session.is_none() {
                break;
            }
        }
    }

    expire_pending_deliveries(slot, events, now);
    expire_channel_list(slot, events, now);

    if slot.session.is_some() {
        expire_typing(slot, events, now);
    }

    if slot.session.is_some()
        && matches!(slot.network.connection, ConnectionState::Registered { .. })
    {
        let action = slot
            .watchdog
            .as_mut()
            .map(|watchdog| watchdog.poll(now))
            .unwrap_or(WatchdogAction::Idle);
        match action {
            WatchdogAction::SendPing(token) => {
                slot.pending_ping_token = Some(token.clone());
                slot.ping_sent_at = Some(now);
                enqueue_line(slot, events, &format!("PING :{token}"), now);
            }
            WatchdogAction::TimedOut => {
                slot.pending_ping_token = None;
                slot.ping_sent_at = None;
                handle_connection_loss(slot, events, now, DisconnectReason::PingTimeout);
            }
            WatchdogAction::Idle => {}
        }
    }

    if slot.session.is_some() {
        let mut ready = Vec::new();
        while let Some(line) = slot.limiter.pop_ready(now) {
            ready.push(line);
            if ready.len() >= 64 {
                break;
            }
        }
        for line in ready {
            let Some(session) = &slot.session else {
                break;
            };
            match session.try_send(SessionCommand::SendLine(line.clone())) {
                Ok(()) => {
                    runtime.record_raw_line(slot.id, RawLogDirection::Out, &line);
                }
                Err(TrySendError::Full(_)) => {
                    push_outbound_queue_full(slot, events, now);
                }
                Err(TrySendError::Disconnected(_)) => break,
            }
        }
    }

    if let Some((state, due)) = slot.deferred_registered.clone() {
        if now >= due && slot.network.connection == state {
            slot.deferred_registered = None;
            events.push(
                Event::ServerStateChanged {
                    server_id: slot.id,
                    state,
                },
                now,
            );
        }
    }
}

fn drain_session_events(slot: &mut ServerSlot) {
    if let Some(session) = &slot.session {
        while session.events().try_recv().is_ok() {}
    }
}

fn begin_connect(
    slot: &mut ServerSlot,
    events: &mut EventCollector,
    engine_config: &EngineConfig,
    tls_connector: &EngineTlsConnector,
    now: Instant,
) {
    let tls_enabled = slot.config.tls_mode == TlsMode::Tls;
    let attempt = slot.connect_attempt.max(1);
    set_connection_state(
        slot,
        events,
        now,
        ConnectionState::Connecting {
            attempt,
            tls_enabled,
        },
    );
    slot.last_rtt_ms = None;
    events.push(
        Event::ServerNetworkStatus {
            server_id: slot.id,
            rtt_ms: None,
            tls_enabled,
        },
        now,
    );
    let proxy = match slot.config.proxy.as_ref() {
        Some(cfg) => {
            let Some(kind) = ProxyKind::parse(&cfg.kind) else {
                let message = format!("Unsupported proxy kind '{}'", cfg.kind);
                push_status_message(slot, events, &message, now);
                push_simple_notice(
                    events,
                    Some(slot.id),
                    NoticeSeverity::Error,
                    "Invalid proxy configuration",
                    &message,
                    now,
                );
                set_connection_state(
                    slot,
                    events,
                    now,
                    ConnectionState::Disconnected {
                        reason: Some(DisconnectReason::NetworkError(message)),
                    },
                );
                return;
            };
            Some(ProxyConfig {
                kind,
                host: cfg.host.clone(),
                port: cfg.port,
                username: None,
                password: None,
            })
        }
        None => None,
    };

    let connect_text = if let Some(ref p) = proxy {
        format!(
            "Connecting to {}:{} via {} proxy {}:{} (attempt {attempt})...",
            slot.config.host,
            slot.config.port,
            p.kind.as_str(),
            p.host,
            p.port
        )
    } else {
        format!(
            "Connecting to {}:{} (attempt {attempt})...",
            slot.config.host, slot.config.port
        )
    };
    push_status_message(slot, events, &connect_text, now);

    let handshake_timeout = if tls_enabled {
        CONNECT_TIMEOUT
    } else {
        STREAM_READ_TIMEOUT
    };
    let transport_config = TransportConfig {
        host: slot.config.host.clone(),
        port: slot.config.port,
        tls_mode: slot.config.tls_mode,
        connect_timeout: CONNECT_TIMEOUT,
        read_timeout: Some(handshake_timeout),
        write_timeout: Some(WRITE_TIMEOUT),
        proxy,
    };

    match connect_transport(&transport_config, tls_connector) {
        Ok(stream) => {
            if tls_enabled {
                if let Some(socket) = tls_connector.take_socket() {
                    let _ = socket.set_read_timeout(Some(STREAM_READ_TIMEOUT));
                }
            }
            let shared = Arc::new(FairStream::new(stream));
            let reader = SharedReader(Arc::clone(&shared));
            let writer = SharedWriter(shared);
            let session_config = SessionConfig {
                outbound_capacity: engine_config.outbound_queue_capacity.max(1),
                inbound_capacity: SESSION_INBOUND_CAPACITY.max(1),
            };
            slot.session = Some(SessionIo::spawn(reader, writer, session_config));
            slot.cap = CapNegotiator::default();
            slot.playback_requested = false;
            slot.watchdog = Some(PingWatchdog::new(
                engine_config.ping_idle_interval,
                engine_config.ping_timeout,
                now,
            ));
            slot.sasl = slot.config.sasl_client();
            slot.limiter = new_rate_limiter(engine_config);
            slot.connected_at = Some(now);
            slot.cap_ls_done = false;
            slot.cap_finished = false;
            slot.sasl_started = false;
            slot.sasl_in_progress = false;
            slot.pending_ping_token = None;
            slot.ping_sent_at = None;
            slot.pending_close_at = None;
            slot.alt_nick_index = 0;
            slot.current_nick = slot.config.nick.clone();

            set_connection_state(
                slot,
                events,
                now,
                ConnectionState::Negotiating {
                    cap_ls_done: false,
                    sasl_in_progress: false,
                },
            );

            let cap_line = slot.cap.start();
            enqueue_line(slot, events, &cap_line, now);
            if let Some(password) = slot
                .config
                .server_password
                .as_deref()
                .filter(|value| !value.is_empty())
            {
                enqueue_line(
                    slot,
                    events,
                    &format!("PASS :{}", sanitize_line_fragment(password)),
                    now,
                );
            }
            let nick = sanitize_line_fragment(&slot.config.nick);
            enqueue_line(slot, events, &format!("NICK {nick}"), now);
            let username = slot
                .config
                .username
                .as_deref()
                .map(sanitize_line_fragment)
                .unwrap_or_else(|| nick.clone());
            let realname = slot
                .config
                .realname
                .as_deref()
                .map(sanitize_line_fragment)
                .unwrap_or_else(|| nick.clone());
            enqueue_line(
                slot,
                events,
                &format!("USER {username} 0 * :{realname}"),
                now,
            );
        }
        Err(err) => {
            let _ = tls_connector.take_socket();
            handle_connect_error(slot, events, err, now);
        }
    }
}

fn handle_connect_error(
    slot: &mut ServerSlot,
    events: &mut EventCollector,
    err: ClientError,
    now: Instant,
) {
    match err {
        ClientError::Tls(kind) => {
            let detail = describe_tls_failure(&kind);
            events.push(
                Event::UserFriendlyNotice {
                    server_id: Some(slot.id),
                    severity: NoticeSeverity::Error,
                    title: "TLS verification failed".to_owned(),
                    body: detail.clone(),
                    action: None,
                    notice_code: Some("tls_failed".to_owned()),
                },
                now,
            );
            let status_text = format!("TLS verification failed: {detail}");
            push_status_message(slot, events, &status_text, now);
            slot.backoff.pause_permanent(detail);
            set_connection_state(
                slot,
                events,
                now,
                ConnectionState::Disconnected {
                    reason: Some(DisconnectReason::TlsError(format!("{kind:?}"))),
                },
            );
        }
        ClientError::TlsBackendUnavailable => {
            let detail =
                "TLS backend is unavailable; cannot establish a secure connection.".to_owned();
            events.push(
                Event::UserFriendlyNotice {
                    server_id: Some(slot.id),
                    severity: NoticeSeverity::Error,
                    title: "TLS verification failed".to_owned(),
                    body: detail.clone(),
                    action: None,
                    notice_code: Some("tls_failed".to_owned()),
                },
                now,
            );
            let status_text = format!("TLS verification failed: {detail}");
            push_status_message(slot, events, &status_text, now);
            slot.backoff.pause_permanent(detail);
            set_connection_state(
                slot,
                events,
                now,
                ConnectionState::Disconnected {
                    reason: Some(DisconnectReason::TlsError(
                        "TLS backend unavailable".to_owned(),
                    )),
                },
            );
        }
        ClientError::Io(io_err) => {
            let message = io_err.to_string();
            emit_network_error_notice(slot, events, &message, now);
            schedule_reconnect(slot, events, now, DisconnectReason::NetworkError(message));
        }
        ClientError::Proto(proto_err) => {
            let message = proto_err.to_string();
            emit_network_error_notice(slot, events, &message, now);
            schedule_reconnect(slot, events, now, DisconnectReason::NetworkError(message));
        }
    }
}

fn emit_network_error_notice(
    slot: &mut ServerSlot,
    events: &mut EventCollector,
    detail: &str,
    now: Instant,
) {
    let body = format!(
        "Could not connect to {}:{} — {detail}",
        slot.config.host, slot.config.port
    );
    events.push(
        Event::UserFriendlyNotice {
            server_id: Some(slot.id),
            severity: NoticeSeverity::Error,
            title: "Connection failed".to_owned(),
            body: body.clone(),
            action: None,
            notice_code: Some("connection_failed".to_owned()),
        },
        now,
    );
    push_status_message(slot, events, &format!("Connection failed: {body}"), now);
}

fn describe_tls_failure(kind: &TlsFailureKind) -> String {
    match kind {
        TlsFailureKind::UnknownIssuer => {
            "Connection is not trusted — the server certificate could not be verified by the \
             system trust store (possible misconfiguration or interception)."
                .to_owned()
        }
        TlsFailureKind::CertificateExpired => {
            "Connection is not trusted — the server certificate has expired or is not yet \
             valid."
                .to_owned()
        }
        TlsFailureKind::HostnameMismatch => {
            "Connection is not trusted — the server certificate does not match the hostname."
                .to_owned()
        }
        TlsFailureKind::HandshakeFailed(_) => {
            "TLS handshake failed — the secure connection could not be established.".to_owned()
        }
    }
}

fn handle_line(slot: &mut ServerSlot, events: &mut EventCollector, line: &[u8], now: Instant) {
    let Ok(raw) = parse_raw_message(line) else {
        return;
    };
    let message = raw.to_owned_message(slot.config.fallback_encoding());
    let command = message.command.as_str();
    let params = &message.params;

    if command == "PING" {
        if let Some(watchdog) = slot.watchdog.as_mut() {
            watchdog.on_activity(now);
        }
        let token = params.last().map(String::as_str).unwrap_or("");
        enqueue_line(slot, events, &format!("PONG :{token}"), now);
        return;
    }

    if command == "PONG" {
        handle_pong(slot, events, params, now);
        return;
    }

    if let Some(watchdog) = slot.watchdog.as_mut() {
        watchdog.on_activity(now);
    }

    match command {
        "001" => {
            let nick = params
                .first()
                .map(|value| sanitize_remote_plain(value))
                .filter(|value| !value.is_empty())
                .unwrap_or_else(|| slot.current_nick.clone());
            slot.current_nick = nick.clone();
            slot.cap_ls_done = true;
            slot.sasl_in_progress = false;
            let casemapping = slot.network.isupport.casemapping;
            let registered = ConnectionState::Registered {
                current_nick: nick.clone(),
                casemapping,
            };
            if slot.network.connection != registered {
                slot.network.connection = registered.clone();
                slot.deferred_registered = Some((registered, now + REGISTERED_STATUS_GRACE));
            }
            let details = numeric_text_after_target(params);
            let text = if details.is_empty() {
                format!("Registered as {nick}.")
            } else {
                format!("Registered as {nick}: {details}")
            };
            push_status_message(slot, events, &text, now);
            send_post_registration_commands(slot, events, now);
        }
        "002" | "003" | "004" => {
            let details = numeric_text_after_target(params);
            if !details.is_empty() {
                push_status_message(slot, events, &details, now);
            }
        }
        "005" => {
            for token in params.iter().skip(1) {
                slot.network.isupport.apply_token(token);
            }
            let tokens: Vec<&str> = params
                .iter()
                .skip(1)
                .map(String::as_str)
                .filter(|token| !token.contains(' '))
                .collect();
            let text = if tokens.is_empty() {
                "Server features updated.".to_owned()
            } else {
                format!("Server features: {}", tokens.join(" "))
            };
            push_status_message(slot, events, &text, now);
        }
        "375" => {
            let details = numeric_text_after_target(params);
            let text = if details.is_empty() {
                "Message of the day".to_owned()
            } else {
                details
            };
            push_status_message(slot, events, &text, now);
        }
        "372" => {
            let details = numeric_text_after_target(params);
            if !details.is_empty() {
                push_status_message(slot, events, &details, now);
            }
        }
        "376" => {
            let details = numeric_text_after_target(params);
            let text = if details.is_empty() {
                "End of message of the day".to_owned()
            } else {
                details
            };
            push_status_message(slot, events, &text, now);
        }
        "CAP" => handle_cap_line(slot, events, params, now),
        "AUTHENTICATE" => handle_sasl_challenge(slot, events, params, now),
        "PRIVMSG" => handle_chat_message(slot, events, &message, MessageKind::Chat, now),
        "NOTICE" => {
            if is_server_notice(slot, &message) {
                let text = message
                    .params
                    .get(1)
                    .map(String::as_str)
                    .unwrap_or_default();
                let sender = message.prefix.as_deref().map(sanitize_remote_plain);
                push_status_message_from(slot, events, sender.as_deref(), text, now);
            } else {
                handle_chat_message(slot, events, &message, MessageKind::Notice, now);
            }
        }
        "TAGMSG" => handle_tagmsg(slot, events, &message, now),
        "JOIN" => handle_join(slot, events, &message, now),
        "PART" => handle_part(slot, events, &message, now),
        "QUIT" => handle_quit(slot, events, &message, now),
        "NICK" => handle_nick(slot, events, &message, now),
        "MODE" => handle_mode(slot, events, &message, now),
        "TOPIC" => handle_topic(slot, events, &message, now),
        "KICK" => handle_kick(slot, events, &message, now),
        "AWAY" => handle_away(slot, events, &message, now),
        "353" => handle_names_reply(slot, events, &message, now),
        "366" => handle_names_end(slot, events, &message, now),
        "301" => {
            if !handle_whois_away_numeric(slot, events, params, now) {
                handle_generic_numeric(slot, events, command, params, now);
            }
        }
        "311" | "312" | "313" | "317" | "318" => {
            if !handle_whois_numeric(slot, events, command, params, now) {
                handle_generic_numeric(slot, events, command, params, now);
            }
        }
        "321" => {
            if slot.pending_list.is_none() {
                slot.pending_list = Some(PendingChannelList {
                    dirty: Vec::new(),
                    truncated: false,
                    started_at: now,
                    last_entry_at: now,
                    last_flush_at: now,
                    is_background: false,
                });
            }
        }
        "322" => handle_list_entry(slot, params, now),
        "323" => handle_list_end(slot, events, now),
        "475" => {
            let channel = params
                .get(1)
                .map(|value| sanitize_remote_plain(value))
                .filter(|value| !value.is_empty())
                .unwrap_or_else(|| "that channel".to_owned());
            let title = format!("Cannot join '{channel}' (bad channel key)");
            // EN fallback text; localization is owned by TASK-10.01.
            let body = "The channel key is incorrect or missing. Ask a channel operator for the correct key and try again.";
            push_simple_notice(
                events,
                Some(slot.id),
                NoticeSeverity::Error,
                &title,
                body,
                now,
            );
            push_status_message(slot, events, &format!("475: {title}"), now);
        }
        "305" => {
            push_simple_notice(
                events,
                Some(slot.id),
                NoticeSeverity::Info,
                "Away status cleared",
                "You are no longer marked as away.",
                now,
            );
            push_status_message(slot, events, "Away status cleared.", now);
        }
        "306" => {
            let details = numeric_text_after_target(params);
            let body = if details.is_empty() {
                "You are marked as away.".to_owned()
            } else {
                format!("You are marked as away: {details}")
            };
            let status = if details.is_empty() {
                "Away status set.".to_owned()
            } else {
                format!("Away status set: {details}")
            };
            push_simple_notice(
                events,
                Some(slot.id),
                NoticeSeverity::Info,
                "Away status set",
                &body,
                now,
            );
            push_status_message(slot, events, &status, now);
        }
        "332" => handle_topic_numeric(slot, events, &message, now),
        "333" => handle_topic_who_numeric(slot, events, &message, now),
        "BATCH" => handle_batch(slot, events, &message, now),
        "421" => handle_unknown_command_numeric(slot, events, params, now),
        "903" | "904" | "905" | "906" | "908" => {
            if slot.sasl.is_some() {
                handle_sasl_numeric(slot, events, command, params, now);
                return;
            }
            handle_generic_numeric(slot, events, command, params, now);
        }
        "900" => {}
        "433" => {
            if let Some(next) = next_alt_nick(slot) {
                slot.current_nick = next.clone();
                enqueue_line(
                    slot,
                    events,
                    &format!("NICK {}", sanitize_line_fragment(&next)),
                    now,
                );
                push_status_message(
                    slot,
                    events,
                    &format!("Nickname in use; trying alternate nick {next}."),
                    now,
                );
            } else {
                handle_generic_numeric(slot, events, command, params, now);
            }
        }
        "FAIL" => {
            let clean: Vec<String> = params.iter().map(|p| sanitize_remote_plain(p)).collect();
            let refs: Vec<&str> = clean.iter().map(String::as_str).collect();
            let notice_pushed =
                if let Some(notice) = translate_irc_error(Some(slot.id), "FAIL", &refs) {
                    events.push(notice, now);
                    true
                } else {
                    false
                };
            let failed_command = clean.first().map(String::as_str).unwrap_or("");
            if failed_command.eq_ignore_ascii_case("PRIVMSG") {
                let matched_target = clean.iter().skip(2).find(|candidate| {
                    slot.pending_deliveries
                        .iter()
                        .any(|pending| pending.target.eq_ignore_ascii_case(candidate))
                });
                let failed = match matched_target {
                    Some(target) => fail_pending_deliveries_for_target(slot, events, target, now),
                    None => fail_all_pending_deliveries(slot, events, now),
                };
                if failed > 0 && !notice_pushed {
                    let description = clean
                        .last()
                        .map(String::as_str)
                        .unwrap_or("The server rejected the message.");
                    push_simple_notice(
                        events,
                        Some(slot.id),
                        NoticeSeverity::Error,
                        "Message not delivered",
                        description,
                        now,
                    );
                }
            }
            if !clean.is_empty() {
                push_status_message(slot, events, &format!("FAIL: {}", clean.join(" ")), now);
            }
        }
        _ => {
            if command.bytes().all(|b| b.is_ascii_digit()) {
                handle_generic_numeric(slot, events, command, params, now);
            }
        }
    }
}

fn handle_pong(
    slot: &mut ServerSlot,
    events: &mut EventCollector,
    params: &[String],
    now: Instant,
) {
    let token = params.last().map(String::as_str).unwrap_or("");
    let matched = match (&slot.pending_ping_token, slot.watchdog.as_mut()) {
        (Some(expected), Some(watchdog)) if expected == token => {
            let ok = watchdog.on_pong(token, now);
            if ok { Some(true) } else { Some(false) }
        }
        (Some(_), Some(_)) => Some(false),
        _ => None,
    };

    match matched {
        Some(true) => {
            if let Some(sent_at) = slot.ping_sent_at.take() {
                let rtt = now.saturating_duration_since(sent_at);
                let rtt_ms = u64::try_from(rtt.as_millis()).unwrap_or(u64::MAX);
                slot.last_rtt_ms = Some(rtt_ms);
                events.push(
                    Event::ServerNetworkStatus {
                        server_id: slot.id,
                        rtt_ms: Some(rtt_ms),
                        tls_enabled: slot.config.tls_mode == TlsMode::Tls,
                    },
                    now,
                );
            }
            slot.pending_ping_token = None;
        }
        Some(false) => {
            if let Some(watchdog) = slot.watchdog.as_mut() {
                watchdog.on_activity(now);
            }
        }
        None => {
            if let Some(watchdog) = slot.watchdog.as_mut() {
                watchdog.on_activity(now);
            }
        }
    }
}

fn handle_cap_line(
    slot: &mut ServerSlot,
    events: &mut EventCollector,
    params: &[String],
    now: Instant,
) {
    let subcommand = params.get(1).map(String::as_str).unwrap_or("");
    let caps_list = if params.len() >= 3 {
        params.last().map(String::as_str).unwrap_or("")
    } else {
        ""
    };
    let is_multiline = params.len() >= 4 && params.get(2).map(String::as_str) == Some("*");

    let filtered_caps;
    let caps_for_negotiator =
        if subcommand.eq_ignore_ascii_case("LS") || subcommand.eq_ignore_ascii_case("NEW") {
            filtered_caps = filter_caps_for_toggles(caps_list, &slot.runtime.caps);
            filtered_caps.as_str()
        } else {
            caps_list
        };
    let action = slot
        .cap
        .handle_cap(subcommand, is_multiline, caps_for_negotiator);

    if subcommand.eq_ignore_ascii_case("LS") && !is_multiline {
        slot.cap_ls_done = true;
        update_negotiating_state(slot, events, now);
    }

    match action {
        CapAction::Send(lines) => {
            for line in lines {
                if line.eq_ignore_ascii_case("CAP END") {
                    slot.cap_finished = true;
                }
                enqueue_line(slot, events, &line, now);
            }
        }
        CapAction::Finished => {
            slot.cap_ls_done = true;
            finish_cap_negotiation(slot, events, now);
        }
        CapAction::Unsupported => {
            slot.cap_ls_done = true;
            slot.cap_finished = true;
            slot.sasl_in_progress = false;
            update_negotiating_state(slot, events, now);
        }
        CapAction::None => {}
    }
}

fn filter_caps_for_toggles(caps_list: &str, toggles: &CapToggles) -> String {
    let mut out = String::new();
    for token in caps_list.split_whitespace() {
        let name = token.split('=').next().unwrap_or(token);
        let normalized = name.to_ascii_lowercase();
        if !toggles.allows(&normalized) {
            continue;
        }
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(token);
    }
    out
}

fn finish_cap_negotiation(slot: &mut ServerSlot, events: &mut EventCollector, now: Instant) {
    let sasl_available = slot.sasl.is_some() && slot.cap.is_enabled("sasl");
    if sasl_available && !slot.sasl_started && !slot.cap_finished {
        slot.sasl_started = true;
        slot.sasl_in_progress = true;
        update_negotiating_state(slot, events, now);
        if let Some(sasl) = &slot.sasl {
            let line = sasl.start();
            enqueue_line(slot, events, &line, now);
        }
        return;
    }

    slot.sasl_in_progress = false;
    if !slot.cap_finished {
        if let CapAction::Send(lines) = slot.cap.finish() {
            for line in lines {
                enqueue_line(slot, events, &line, now);
            }
        }
        slot.cap_finished = true;
    }
    update_negotiating_state(slot, events, now);
}

fn handle_sasl_challenge(
    slot: &mut ServerSlot,
    events: &mut EventCollector,
    params: &[String],
    now: Instant,
) {
    let payload = params.first().map(String::as_str).unwrap_or("+");
    let action = slot
        .sasl
        .as_ref()
        .map(|sasl| sasl.handle_challenge(payload));
    match action {
        Some(SaslAction::Send(lines)) => {
            for line in lines {
                enqueue_line(slot, events, &line, now);
            }
        }
        Some(SaslAction::FailedDisconnect { code }) => {
            let params_ref: Vec<&str> = params.iter().map(String::as_str).collect();
            fail_sasl(slot, events, code, &params_ref, now);
        }
        Some(SaslAction::Succeeded) => finish_sasl_success(slot, events, now),
        Some(SaslAction::FailedContinue | SaslAction::AvailableMechanisms(_)) | None => {}
    }
}

fn handle_sasl_numeric(
    slot: &mut ServerSlot,
    events: &mut EventCollector,
    command: &str,
    params: &[String],
    now: Instant,
) {
    let Ok(code) = command.parse::<u16>() else {
        return;
    };
    let params_ref: Vec<&str> = params.iter().map(String::as_str).collect();
    let action = slot
        .sasl
        .as_ref()
        .and_then(|sasl| sasl.handle_numeric(code, &params_ref));
    match action {
        Some(SaslAction::Succeeded) => finish_sasl_success(slot, events, now),
        Some(SaslAction::FailedDisconnect { code: fail_code }) => {
            fail_sasl(slot, events, fail_code, &params_ref, now);
        }
        Some(SaslAction::FailedContinue) => {
            fail_sasl(slot, events, code, &params_ref, now);
        }
        Some(SaslAction::Send(_) | SaslAction::AvailableMechanisms(_)) | None => {}
    }
}

fn finish_sasl_success(slot: &mut ServerSlot, events: &mut EventCollector, now: Instant) {
    slot.sasl_in_progress = false;
    update_negotiating_state(slot, events, now);
    if !slot.cap_finished {
        if let CapAction::Send(lines) = slot.cap.finish() {
            for line in lines {
                enqueue_line(slot, events, &line, now);
            }
        }
        slot.cap_finished = true;
    }
}

fn fail_sasl(
    slot: &mut ServerSlot,
    events: &mut EventCollector,
    code: u16,
    params: &[&str],
    now: Instant,
) {
    let code_str = code.to_string();
    let raw_stripped: Vec<&str> = if params.len() > 1 {
        params[1..].to_vec()
    } else {
        params.to_vec()
    };
    let clean: Vec<String> = raw_stripped
        .iter()
        .map(|p| sanitize_remote_plain(p))
        .collect();
    let stripped: Vec<&str> = clean.iter().map(String::as_str).collect();
    let translated =
        irc_core::human_errors::translate_irc_error(Some(slot.id), &code_str, &stripped);
    let notice = translated.unwrap_or_else(|| Event::UserFriendlyNotice {
        server_id: Some(slot.id),
        severity: NoticeSeverity::Error,
        title: "SASL authentication failed".to_owned(),
        body: format!("The server rejected SASL authentication (code {code})."),
        action: Some(SuggestedAction::EditCredentials(slot.id)),
        notice_code: Some("sasl_failed".to_owned()),
    });
    let status_text = match &notice {
        Event::UserFriendlyNotice { title, body, .. } => {
            format!("SASL authentication failed: {title} — {body}")
        }
        _ => format!("SASL authentication failed (code {code})."),
    };
    events.push(notice, now);
    push_status_message(slot, events, &status_text, now);

    slot.reconnect_at = None;
    slot.backoff.pause_permanent("SASL authentication failed");
    if let Some(connected_at) = slot.connected_at {
        let _ = slot.backoff.record_disconnect(connected_at, now);
    }
    teardown_session(slot);
    // Re-assert pause after teardown/record_disconnect so no reconnect is scheduled.
    slot.backoff.pause_permanent("SASL authentication failed");
    set_connection_state(
        slot,
        events,
        now,
        ConnectionState::Disconnected {
            reason: Some(DisconnectReason::SaslFailed),
        },
    );
}

fn handle_unknown_command_numeric(
    slot: &mut ServerSlot,
    events: &mut EventCollector,
    params: &[String],
    now: Instant,
) {
    let failed = params.get(1).map(String::as_str).unwrap_or("");
    let action = slot.cap.handle_unknown_command(failed);
    if action == CapAction::Unsupported {
        slot.cap_ls_done = true;
        slot.cap_finished = true;
        slot.sasl_in_progress = false;
        update_negotiating_state(slot, events, now);
    }
    let clean: Vec<String> = params.iter().map(|p| sanitize_remote_plain(p)).collect();
    if !clean.is_empty() {
        push_status_message(slot, events, &format!("421: {}", clean.join(" ")), now);
    }
}

fn handle_generic_numeric(
    slot: &mut ServerSlot,
    events: &mut EventCollector,
    command: &str,
    params: &[String],
    now: Instant,
) {
    let raw_stripped: Vec<&str> = if params.len() > 1 {
        params[1..].iter().map(String::as_str).collect()
    } else {
        params.iter().map(String::as_str).collect()
    };
    let clean: Vec<String> = raw_stripped
        .iter()
        .map(|p| sanitize_remote_plain(p))
        .collect();
    let stripped: Vec<&str> = clean.iter().map(String::as_str).collect();
    let notice_pushed = if let Some(notice) =
        irc_core::human_errors::translate_irc_error(Some(slot.id), command, &stripped)
    {
        events.push(notice, now);
        true
    } else {
        false
    };
    if is_delivery_failure_numeric(command) {
        let target = params
            .get(1)
            .map(|value| sanitize_remote_plain(value))
            .unwrap_or_default();
        if !target.is_empty() {
            let failed = fail_pending_deliveries_for_target(slot, events, &target, now);
            if failed > 0 && !notice_pushed {
                push_simple_notice(
                    events,
                    Some(slot.id),
                    NoticeSeverity::Error,
                    "Message not delivered",
                    &format!("The server rejected the message to {target} (numeric {command})."),
                    now,
                );
            }
        }
    }
    let details = clean
        .iter()
        .filter(|value| !value.is_empty())
        .cloned()
        .collect::<Vec<_>>()
        .join(" ");
    let text = if details.is_empty() {
        format!("Server numeric {command}")
    } else {
        format!("{command}: {details}")
    };
    push_status_message(slot, events, &text, now);
}

fn is_delivery_failure_numeric(command: &str) -> bool {
    matches!(command, "401" | "403" | "404" | "405" | "442")
}

fn update_negotiating_state(slot: &mut ServerSlot, events: &mut EventCollector, now: Instant) {
    if slot.session.is_none()
        || matches!(
            slot.network.connection,
            ConnectionState::Registered { .. }
                | ConnectionState::Disconnected { .. }
                | ConnectionState::Reconnecting { .. }
        )
    {
        return;
    }
    set_connection_state(
        slot,
        events,
        now,
        ConnectionState::Negotiating {
            cap_ls_done: slot.cap_ls_done,
            sasl_in_progress: slot.sasl_in_progress,
        },
    );
}

fn handle_connection_loss(
    slot: &mut ServerSlot,
    events: &mut EventCollector,
    now: Instant,
    reason: DisconnectReason,
) {
    if let Some(connected_at) = slot.connected_at {
        let _ = slot.backoff.record_disconnect(connected_at, now);
    }
    teardown_session(slot);
    schedule_reconnect(slot, events, now, reason);
}

fn schedule_reconnect(
    slot: &mut ServerSlot,
    events: &mut EventCollector,
    now: Instant,
    reason: DisconnectReason,
) {
    let reason_text = describe_disconnect_reason(&reason);
    if !slot.config.reconnect {
        set_connection_state(
            slot,
            events,
            now,
            ConnectionState::Disconnected {
                reason: Some(reason),
            },
        );
        push_status_message(slot, events, &format!("Disconnected: {reason_text}."), now);
        return;
    }
    if let Some(delay) = slot.backoff.next_delay() {
        slot.connect_attempt = slot.backoff.attempt().saturating_add(1);
        slot.reconnect_at = Some(now + delay);
        let next_retry_ms = u64::try_from(delay.as_millis()).unwrap_or(u64::MAX);
        let attempt = slot.connect_attempt;
        set_connection_state(
            slot,
            events,
            now,
            ConnectionState::Reconnecting {
                attempt,
                next_retry_ms,
                last_error: reason,
            },
        );
        push_status_message(
            slot,
            events,
            &format!(
                "Connection lost ({reason_text}). Reconnecting attempt {attempt} in {next_retry_ms} ms."
            ),
            now,
        );
    } else {
        set_connection_state(
            slot,
            events,
            now,
            ConnectionState::Disconnected {
                reason: Some(reason),
            },
        );
        push_status_message(slot, events, &format!("Disconnected: {reason_text}."), now);
    }
}

fn teardown_session(slot: &mut ServerSlot) {
    slot.pending_ping_token = None;
    slot.ping_sent_at = None;
    slot.last_rtt_ms = None;
    slot.watchdog = None;
    slot.cap = CapNegotiator::default();
    slot.sasl = None;
    slot.cap_ls_done = false;
    slot.cap_finished = false;
    slot.sasl_started = false;
    slot.sasl_in_progress = false;
    slot.network.active_batches.clear();
    slot.history_batches.clear();
    slot.pending_history.clear();
    slot.names_accum.clear();
    slot.whois = None;
    slot.typer_snapshots.clear();
    slot.last_list_at = None;
    slot.pending_list = None;
    if let Some(session) = slot.session.take() {
        drain_session(session)
    }
    slot.connected_at = None;
}

fn drain_session(session: SessionIo) {
    while session.events().try_recv().is_ok() {}
    session.shutdown();
}

fn enqueue_line(slot: &mut ServerSlot, events: &mut EventCollector, line: &str, now: Instant) {
    let _ = try_enqueue_line(slot, events, line, now);
}

fn try_enqueue_line(
    slot: &mut ServerSlot,
    events: &mut EventCollector,
    line: &str,
    now: Instant,
) -> bool {
    if line.is_empty() {
        return false;
    }
    let command_name = command_token(line);
    let priority = classify_command(command_name);
    match slot.limiter.enqueue(priority, line.to_owned()) {
        Ok(()) => true,
        Err(QueueFull) => {
            push_outbound_queue_full(slot, events, now);
            false
        }
    }
}

fn command_token(line: &str) -> &str {
    let trimmed = line.trim_start();
    if let Some(rest) = trimmed.strip_prefix('@') {
        if let Some((_, after_tags)) = rest.split_once(' ') {
            return after_tags.split_whitespace().next().unwrap_or("");
        }
        return "";
    }
    trimmed.split_whitespace().next().unwrap_or("")
}

fn push_outbound_queue_full(slot: &ServerSlot, events: &mut EventCollector, now: Instant) {
    events.push(
        Event::UserFriendlyNotice {
            server_id: Some(slot.id),
            severity: NoticeSeverity::Warning,
            title: "Outbound queue is full".to_owned(),
            body: "More commands are queued than the network can send. Some commands were \
                   dropped."
                .to_owned(),
            action: None,
            notice_code: Some("queue_full".to_owned()),
        },
        now,
    );
}

fn set_connection_state(
    slot: &mut ServerSlot,
    events: &mut EventCollector,
    now: Instant,
    state: ConnectionState,
) {
    if slot.network.connection == state {
        return;
    }
    slot.deferred_registered = None;
    slot.network.connection = state.clone();
    events.push(
        Event::ServerStateChanged {
            server_id: slot.id,
            state,
        },
        now,
    );
}

/// Conservative reserved bytes for a server prefix (`:nick!user@host `).
const PREFIX_OVERHEAD: usize = 64;

fn is_registered(slot: &ServerSlot) -> bool {
    matches!(slot.network.connection, ConnectionState::Registered { .. }) && slot.session.is_some()
}

fn notice_code_for_title(title: &str) -> &'static str {
    if title.starts_with("Cannot join '") {
        return "channel_key_invalid";
    }
    if title.starts_with("WHOIS ") {
        return "whois_result";
    }
    match title {
        "Proxy not implemented" => "proxy_not_implemented",
        "Invalid settings" => "config_invalid",
        "Could not save settings" => "config_save_failed",
        "Unknown channel" => "unknown_channel",
        "Export unavailable" => "export_unavailable",
        "Channel exported" => "channel_exported",
        "Could not export channel" => "export_failed",
        "Invalid reaction" => "invalid_reaction",
        "Away status cleared" => "away_off",
        "Away status set" => "away_on",
        "Message not delivered" => "message_not_delivered",
        "Message rejected" => "message_rejected",
        "History message rejected" => "history_message_rejected",
        "Topic rejected" => "topic_rejected",
        "Kicked from channel" => "kicked",
        "Not connected" => "not_connected",
        "Cannot message status buffer" => "status_buffer_readonly",
        "Invalid target" => "invalid_target",
        "Message is too long" => "message_too_long",
        "Invalid reply target" => "invalid_reply_target",
        "Message could not be split" => "message_not_splittable",
        "Message split" => "message_split",
        "Message delivery timed out" => "message_delivery_timeout",
        "Missing channel name" => "missing_channel_name",
        "Invalid channel name" => "invalid_channel_name",
        "Invalid channel key" => "invalid_channel_key",
        "Invalid list filter" => "invalid_list_filter",
        "List throttled" => "list_throttled",
        "Channel list unavailable" => "channel_list_unavailable",
        "No active channel" => "no_active_channel",
        "Status buffer cannot be closed" => "status_buffer_cannot_close",
        "Slash command error" => "slash_command_error",
        "Invalid ban command" => "invalid_ban_command",
        "Permission denied" => "permission_denied",
        "Invalid raw IRC line" => "invalid_raw_line",
        "Raw IRC line" => "raw_line_warning",
        "Invalid notice" => "invalid_notice",
        "Invalid nickname" => "invalid_nickname",
        "Invalid mode command" => "invalid_mode_command",
        "Nothing to clear" => "nothing_to_clear",
        "Help" => "help",
        "Cannot ignore yourself" => "cannot_ignore_self",
        "Ignored users" => "ignored_users",
        _ => "notice",
    }
}

fn push_simple_notice(
    events: &mut EventCollector,
    server_id: Option<ServerId>,
    severity: NoticeSeverity,
    title: &str,
    body: &str,
    now: Instant,
) {
    events.push(
        Event::UserFriendlyNotice {
            server_id,
            severity,
            title: title.to_owned(),
            body: body.to_owned(),
            action: None,
            notice_code: Some(notice_code_for_title(title).to_owned()),
        },
        now,
    );
}

fn now_unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX))
        .unwrap_or(0)
}

fn parse_server_time_ms(value: &str) -> Option<u64> {
    let bytes = value.as_bytes();
    if bytes.len() < 20 {
        return None;
    }
    if bytes.get(4) != Some(&b'-')
        || bytes.get(7) != Some(&b'-')
        || !matches!(bytes.get(10), Some(b'T' | b't' | b' '))
        || bytes.get(13) != Some(&b':')
        || bytes.get(16) != Some(&b':')
    {
        return None;
    }
    let year = value.get(0..4)?.parse::<i64>().ok()?;
    let month = value.get(5..7)?.parse::<i64>().ok()?;
    let day = value.get(8..10)?.parse::<i64>().ok()?;
    let hour = value.get(11..13)?.parse::<i64>().ok()?;
    let minute = value.get(14..16)?.parse::<i64>().ok()?;
    let second = value.get(17..19)?.parse::<i64>().ok()?;
    if !(1..=12).contains(&month)
        || !(1..=31).contains(&day)
        || !(0..24).contains(&hour)
        || !(0..60).contains(&minute)
        || !(0..=60).contains(&second)
    {
        return None;
    }
    let mut millis = 0i64;
    let mut tail = value.get(19..)?;
    if let Some(rest) = tail.strip_prefix('.') {
        let digits: String = rest.chars().take_while(|ch| ch.is_ascii_digit()).collect();
        if digits.is_empty() || digits.len() > 9 {
            return None;
        }
        let mut factor = 100i64;
        for ch in digits.chars().take(3) {
            millis += ch.to_digit(10)? as i64 * factor;
            factor /= 10;
        }
        tail = rest.get(digits.len()..)?;
    }
    if !matches!(tail, "Z" | "z" | "+00:00" | "-00:00") {
        return None;
    }
    let days = days_from_civil(year, month, day);
    if days < 0 {
        return None;
    }
    let seconds = days
        .checked_mul(86_400)?
        .checked_add(hour * 3_600 + minute * 60 + second.min(59))?;
    let total_ms = seconds.checked_mul(1_000)?.checked_add(millis)?;
    u64::try_from(total_ms).ok()
}

fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let y = if month <= 2 { year - 1 } else { year };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = (month + 9) % 12;
    let doy = (153 * mp + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

fn tag_value<'a>(tags: &'a [(String, Option<String>)], key: &str) -> Option<&'a str> {
    tags.iter()
        .find(|(tag_key, _)| tag_key == key)
        .and_then(|(_, value)| value.as_deref())
}

fn reply_tag_value(tags: &[(String, Option<String>)]) -> Option<String> {
    tag_value(tags, "+draft/reply")
        .or_else(|| tag_value(tags, "draft/reply"))
        .map(sanitize_remote_plain)
        .filter(|value| !value.is_empty())
}

fn prefix_nick(prefix: Option<&str>) -> String {
    let Some(raw) = prefix else {
        return String::new();
    };
    let nick = raw
        .split('!')
        .next()
        .unwrap_or(raw)
        .split('@')
        .next()
        .unwrap_or(raw);
    sanitize_remote_plain(nick)
}

/// Joins numeric reply parameters after the leading target nick parameter.
fn numeric_text_after_target(params: &[String]) -> String {
    let start = usize::from(params.len() > 1);
    params
        .iter()
        .skip(start)
        .map(|param| sanitize_remote_plain(param))
        .filter(|param| !param.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

/// Returns `true` when a `NOTICE` originates from a server rather than a user
/// or channel, so it belongs in the network status buffer.
fn is_server_notice(slot: &ServerSlot, message: &OwnedMessage) -> bool {
    let target = message.params.first().map(String::as_str).unwrap_or("");
    if is_channel_name(slot, target) {
        return false;
    }
    !matches!(
        message.prefix.as_deref(),
        Some(prefix) if prefix.contains('!') || prefix.contains('@')
    )
}

/// Sanitizes untrusted remote text for plain display fields (nicks, channel names,
/// topic setter, tag values) and also drops mIRC formatting control bytes.
fn sanitize_remote_plain(input: &str) -> String {
    sanitize_remote_text(input)
        .chars()
        .filter(|ch| {
            !matches!(
                *ch,
                '\u{0002}'
                    | '\u{0003}'
                    | '\u{0004}'
                    | '\u{000F}'
                    | '\u{0011}'
                    | '\u{0016}'
                    | '\u{001D}'
                    | '\u{001E}'
                    | '\u{001F}'
            )
        })
        .collect()
}

fn is_channel_name(slot: &ServerSlot, name: &str) -> bool {
    is_channel_name_with(&slot.network.isupport, name)
}

fn is_channel_name_with(isupport: &irc_core::state::ISupport, name: &str) -> bool {
    name.chars()
        .next()
        .is_some_and(|first| isupport.chantypes.contains(&first) || matches!(first, '#' | '&'))
}

/// Returns the deterministic status-buffer identifier for a network.
fn status_channel_id(server_id: ServerId) -> ChannelId {
    ChannelId(STATUS_CHANNEL_ID_BASE + u64::from(server_id.0))
}

/// Returns `true` when `id` belongs to the reserved per-network status range.
fn is_status_channel_id(id: ChannelId) -> bool {
    id.0 >= STATUS_CHANNEL_ID_BASE
}

fn find_channel_by_name(slot: &ServerSlot, name: &str) -> Option<ChannelId> {
    let clean = sanitize_remote_plain(name);
    let mapping = slot.network.isupport.casemapping;
    let key = NickKey::normalize(&clean, mapping);
    slot.network
        .channels
        .values()
        .find(|channel| {
            !is_status_channel_id(channel.id) && NickKey::normalize(&channel.name, mapping) == key
        })
        .map(|channel| channel.id)
}

/// Creates the dedicated status buffer for a network if it does not exist yet.
///
/// Status buffers are inserted into `NetworkState.channels` so they flow
/// through `ChannelListUpdated`, scrollback, history, and search like any
/// other buffer. Because `channels` is a `BTreeMap` keyed by `ChannelId` and
/// status IDs live in the reserved high range, the status entry is ordered at
/// the end of the channel list.
fn ensure_status_buffer(
    slot: &mut ServerSlot,
    events: &mut EventCollector,
    now: Instant,
) -> ChannelId {
    let id = status_channel_id(slot.id);
    if let Some(channel) = slot.network.channels.get_mut(&id) {
        channel.joined = true;
        slot.scrollbacks
            .entry(id)
            .or_insert_with(|| ScrollbackBuffer::new(DEFAULT_MAX_MESSAGES));
        slot.next_msg_ids.entry(id).or_insert(0);
        return id;
    }
    let mut channel = ChannelState::new(id, STATUS_BUFFER_NAME.to_owned());
    channel.joined = true;
    slot.network.channels.insert(id, channel);
    slot.scrollbacks
        .entry(id)
        .or_insert_with(|| ScrollbackBuffer::new(DEFAULT_MAX_MESSAGES));
    slot.next_msg_ids.entry(id).or_insert(0);
    emit_channel_list(slot, events, now);
    id
}

fn truncate_utf8(input: &str, max_bytes: usize) -> String {
    if input.len() <= max_bytes {
        return input.to_owned();
    }
    let mut end = max_bytes;
    while end > 0 && !input.is_char_boundary(end) {
        end -= 1;
    }
    input[..end].to_owned()
}

/// Appends a system entry to the network status buffer as a `MessageKind::System`
/// chat message. Status buffers never accrue unread or mention counters.
fn push_status_message_from(
    slot: &mut ServerSlot,
    events: &mut EventCollector,
    sender: Option<&str>,
    text: &str,
    now: Instant,
) {
    let channel_id = ensure_status_buffer(slot, events, now);
    let clean = sanitize_remote_text(text);
    let limited = truncate_utf8(&clean, MAX_FORMAT_INPUT_LEN);
    let spans = match parse_formatted(&limited, slot.theme) {
        Ok(spans) => spans,
        Err(_) => vec![TextSpan {
            kind: SpanKind::Text,
            text: limited,
            style: TextStyle::default(),
        }],
    };
    let sender = sender
        .map(sanitize_remote_plain)
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| STATUS_SENDER.to_owned());
    let sender_key = NickKey::normalize(&sender, slot.network.isupport.casemapping);
    let timestamp_ms = now_unix_ms();
    let prev = prev_meta_from_buffer(slot, channel_id);
    let mut view = build_message_view(
        slot,
        channel_id,
        sender,
        sender_key,
        spans,
        MessageKind::System,
        None,
        timestamp_ms,
        None,
        prev.as_ref(),
    );
    view.avatar_data_uri = None;
    view.nick_color_hex = None;
    view.sender_prefix = None;
    let pushed = slot
        .scrollbacks
        .entry(channel_id)
        .or_insert_with(|| ScrollbackBuffer::new(DEFAULT_MAX_MESSAGES))
        .push_back(view.clone());
    if !pushed {
        return;
    }
    events.push(
        Event::MessagesAppended {
            server_id: slot.id,
            channel_id,
            messages: vec![view],
            unread_delta: 0,
            mention_delta: 0,
        },
        now,
    );
}

fn push_status_message(
    slot: &mut ServerSlot,
    events: &mut EventCollector,
    text: &str,
    now: Instant,
) {
    push_status_message_from(slot, events, None, text, now);
}

/// Appends a channel system event (join/part/quit/nick/mode/topic/kick) to the
/// channel scrollback as a `MessageKind::System` entry with a stable
/// [`SystemEventKind`] code and readable English fallback text.
///
/// System events never increment unread or mention counters. `system_detail`
/// carries the machine-usable part of the event (reason, new nick, mode
/// string, topic text) for UI grouping (e.g. netsplit detection) and i18n.
#[allow(clippy::too_many_arguments)]
fn push_system_event(
    slot: &mut ServerSlot,
    events: &mut EventCollector,
    channel_id: ChannelId,
    sender: &str,
    text: &str,
    event: SystemEventKind,
    detail: Option<String>,
    now: Instant,
) {
    if !slot.scrollbacks.contains_key(&channel_id) {
        return;
    }
    let clean = sanitize_remote_plain(text);
    let limited = truncate_utf8(&clean, MAX_FORMAT_INPUT_LEN);
    let spans = match parse_formatted(&limited, slot.theme) {
        Ok(spans) => spans,
        Err(_) => vec![TextSpan {
            kind: SpanKind::Text,
            text: limited,
            style: TextStyle::default(),
        }],
    };
    let sender = sanitize_remote_plain(sender);
    let sender = if sender.is_empty() {
        STATUS_SENDER.to_owned()
    } else {
        sender
    };
    let sender_key = NickKey::normalize(&sender, slot.network.isupport.casemapping);
    let timestamp_ms = now_unix_ms();
    let prev = prev_meta_from_buffer(slot, channel_id);
    let mut view = build_message_view(
        slot,
        channel_id,
        sender,
        sender_key,
        spans,
        MessageKind::System,
        None,
        timestamp_ms,
        None,
        prev.as_ref(),
    );
    view.avatar_data_uri = None;
    view.nick_color_hex = None;
    view.sender_prefix = None;
    view.system_event = Some(event);
    view.system_detail = detail
        .map(|value| truncate_utf8(&sanitize_remote_plain(&value), MAX_FORMAT_INPUT_LEN))
        .filter(|value| !value.is_empty());
    let pushed = slot
        .scrollbacks
        .get_mut(&channel_id)
        .is_some_and(|buffer| buffer.push_back(view.clone()));
    if !pushed {
        return;
    }
    events.push(
        Event::MessagesAppended {
            server_id: slot.id,
            channel_id,
            messages: vec![view],
            unread_delta: 0,
            mention_delta: 0,
        },
        now,
    );
}

fn describe_disconnect_reason(reason: &DisconnectReason) -> String {
    match reason {
        DisconnectReason::UserRequested => "disconnected by user".to_owned(),
        DisconnectReason::NetworkError(message) => format!("network error: {message}"),
        DisconnectReason::TlsError(message) => format!("TLS error: {message}"),
        DisconnectReason::SaslFailed => "SASL authentication failed".to_owned(),
        DisconnectReason::PingTimeout => "ping timeout".to_owned(),
        DisconnectReason::ServerClosed(message) => format!("server closed connection: {message}"),
    }
}

fn ensure_channel(
    slot: &mut ServerSlot,
    events: &mut EventCollector,
    name: &str,
    now: Instant,
) -> ChannelId {
    let name = sanitize_remote_plain(name);
    if let Some(id) = find_channel_by_name(slot, &name) {
        slot.scrollbacks
            .entry(id)
            .or_insert_with(|| ScrollbackBuffer::new(DEFAULT_MAX_MESSAGES));
        slot.next_msg_ids.entry(id).or_insert(0);
        return id;
    }
    let mut next_id = slot.next_channel_id.max(1);
    while next_id >= STATUS_CHANNEL_ID_BASE
        || slot.network.channels.contains_key(&ChannelId(next_id))
    {
        next_id = next_id.saturating_add(1);
        if next_id >= STATUS_CHANNEL_ID_BASE {
            // Extremely defensive wrap: regular IDs start at 1 and stay far
            // below the reserved status range for any realistic session.
            next_id = 1;
            while slot.network.channels.contains_key(&ChannelId(next_id)) {
                next_id = next_id.saturating_add(1);
            }
            break;
        }
    }
    slot.next_channel_id = next_id.saturating_add(1);
    let id = ChannelId(next_id);
    slot.network
        .channels
        .insert(id, ChannelState::new(id, name.clone()));
    slot.scrollbacks
        .insert(id, ScrollbackBuffer::new(DEFAULT_MAX_MESSAGES));
    slot.next_msg_ids.insert(id, 0);
    emit_channel_list(slot, events, now);
    id
}

fn remove_channel(slot: &mut ServerSlot, id: ChannelId) {
    if is_status_channel_id(id) {
        return;
    }
    slot.network.channels.remove(&id);
    slot.scrollbacks.remove(&id);
    slot.next_msg_ids.remove(&id);
    slot.names_accum.remove(&id);
    slot.typer_snapshots.remove(&id);
    slot.favorites.remove(&id);
    slot.muted.remove(&id);
    if slot.active_channel == Some(id) {
        slot.active_channel = None;
    }
}

fn channel_summaries(slot: &ServerSlot) -> Vec<ChannelSummary> {
    slot.network
        .channels
        .values()
        .map(|channel| {
            let is_status = is_status_channel_id(channel.id);
            let member_count = if is_status {
                0
            } else {
                u32::try_from(channel.members.len()).unwrap_or(u32::MAX)
            };
            let modes = if is_status {
                String::new()
            } else {
                channel.modes.iter().collect()
            };
            ChannelSummary {
                id: channel.id,
                name: sanitize_remote_plain(&channel.name),
                is_direct: !is_status && !is_channel_name(slot, &channel.name),
                is_favorite: !is_status && slot.favorites.contains(&channel.id),
                unread_count: channel.unread_count,
                mention_count: if is_status { 0 } else { channel.mention_count },
                modes,
                member_count,
            }
        })
        .collect()
}

fn emit_channel_list(slot: &ServerSlot, events: &mut EventCollector, now: Instant) {
    events.push(
        Event::ChannelListUpdated {
            server_id: slot.id,
            channels: channel_summaries(slot),
        },
        now,
    );
}

/// Re-emits the current per-server state for a newly loaded frontend.
///
/// The engine keeps running while the WebView reloads, so the new page needs
/// the live connection state, channels, topics, and member lists that would
/// otherwise only arrive through incremental events.
fn handle_resync_ui(slots: &[ServerSlot], events: &mut EventCollector, now: Instant) {
    for slot in slots {
        events.push(
            Event::ServerStateChanged {
                server_id: slot.id,
                state: slot.network.connection.clone(),
            },
            now,
        );
        events.push(
            Event::ServerNetworkStatus {
                server_id: slot.id,
                rtt_ms: slot.last_rtt_ms,
                tls_enabled: slot.config.tls_mode == TlsMode::Tls,
            },
            now,
        );
        emit_channel_list(slot, events, now);
        for channel in slot.network.channels.values() {
            if let Some(topic) = channel.topic.as_deref() {
                if let Ok(topic_spans) = parse_formatted(topic, slot.theme) {
                    events.push(
                        Event::TopicChanged {
                            server_id: slot.id,
                            channel_id: channel.id,
                            topic_spans,
                            set_by: channel.topic_set_by.clone(),
                        },
                        now,
                    );
                }
            }
            if !channel.members.is_empty() {
                let added = channel
                    .members
                    .values()
                    .map(|member| member_view_with(&slot.network.isupport, member))
                    .collect();
                events.push(
                    Event::MembersDelta {
                        server_id: slot.id,
                        channel_id: channel.id,
                        added,
                        removed: Vec::new(),
                        updated: Vec::new(),
                    },
                    now,
                );
            }
        }
    }
}

fn member_view_with(isupport: &irc_core::state::ISupport, member: &ChannelMember) -> MemberView {
    MemberView {
        key: member.key.clone(),
        nick: sanitize_remote_plain(&member.nick),
        highest_prefix: isupport.highest_prefix(&member.modes),
        is_away: member.is_away,
    }
}

struct PrevMeta {
    sender_key: NickKey,
    timestamp_ms: u64,
    kind: MessageKind,
    reply_to: Option<String>,
}

fn prev_meta_from_buffer(slot: &ServerSlot, channel_id: ChannelId) -> Option<PrevMeta> {
    let buffer = slot.scrollbacks.get(&channel_id)?;
    // System entries live in the same scrollback but must not break chat
    // coalescing between two consecutive chat messages by the same sender.
    let last = buffer
        .iter_rev()
        .find(|message| message.kind != MessageKind::System)?;
    Some(PrevMeta {
        sender_key: last.sender_key.clone(),
        timestamp_ms: last.timestamp_ms,
        kind: last.kind,
        reply_to: last.reply_to.clone(),
    })
}

fn sender_prefix_for(
    slot: &ServerSlot,
    channel_id: ChannelId,
    sender_key: &NickKey,
) -> Option<char> {
    let channel = slot.network.channels.get(&channel_id)?;
    let member = channel.members.get(sender_key)?;
    slot.network.isupport.highest_prefix(&member.modes)
}

fn refresh_message_theme(slot: &ServerSlot, channel_id: ChannelId, view: &mut ChatMessageView) {
    view.sender_prefix = sender_prefix_for(slot, channel_id, &view.sender_key);
    if view.kind == MessageKind::System {
        view.avatar_data_uri = None;
        view.nick_color_hex = None;
        return;
    }
    let color = nick_color(&view.sender, slot.theme);
    view.nick_color_hex = Some(format!("#{:02X}{:02X}{:02X}", color.r, color.g, color.b));
    let svg = generate_avatar_svg(&view.sender, slot.theme, 40);
    view.avatar_data_uri = Some(format!(
        "data:image/svg+xml;utf8,{}",
        percent_encode_uri(&svg)
    ));
}

#[allow(clippy::too_many_arguments)]
fn build_message_view(
    slot: &mut ServerSlot,
    channel_id: ChannelId,
    sender: String,
    sender_key: NickKey,
    spans: Vec<TextSpan>,
    kind: MessageKind,
    server_msgid: Option<String>,
    timestamp_ms: u64,
    reply_to: Option<String>,
    prev: Option<&PrevMeta>,
) -> ChatMessageView {
    let sender = sanitize_remote_plain(&sender);
    let server_msgid = server_msgid.map(|value| sanitize_remote_text(&value));
    let reply_to = reply_to.map(|value| sanitize_remote_text(&value));
    let coalesced = prev.is_some_and(|previous| {
        let prev_meta = CoalesceMeta {
            sender_key: &previous.sender_key,
            account: None,
            timestamp_ms: previous.timestamp_ms,
            kind: previous.kind,
            reply_to: previous.reply_to.as_deref(),
        };
        let next_meta = CoalesceMeta {
            sender_key: &sender_key,
            account: None,
            timestamp_ms,
            kind,
            reply_to: reply_to.as_deref(),
        };
        should_coalesce(Some(&prev_meta), &next_meta, DEFAULT_COALESCE_WINDOW_MS)
    });
    let sender_prefix = sender_prefix_for(slot, channel_id, &sender_key);
    let next_id = slot.next_msg_ids.entry(channel_id).or_insert(0);
    let id = MsgId(*next_id);
    *next_id = next_id.saturating_add(1);

    let color = nick_color(&sender, slot.theme);
    let nick_color_hex = Some(format!("#{:02X}{:02X}{:02X}", color.r, color.g, color.b));
    let svg = generate_avatar_svg(&sender, slot.theme, 40);
    let avatar_data_uri = Some(format!(
        "data:image/svg+xml;utf8,{}",
        percent_encode_uri(&svg)
    ));

    ChatMessageView {
        id,
        server_msgid,
        timestamp_ms,
        sender,
        sender_key,
        sender_prefix,
        coalesced,
        kind,
        system_event: None,
        system_detail: None,
        spans,
        reply_to,
        avatar_data_uri,
        nick_color_hex,
        delivery: None,
    }
}

fn percent_encode_uri(input: &str) -> String {
    let mut out = String::with_capacity(input.len() + input.len() / 4);
    for &byte in input.as_bytes() {
        let keep = byte.is_ascii_alphanumeric()
            || matches!(
                byte,
                b'-' | b'.'
                    | b'_'
                    | b'~'
                    | b'!'
                    | b'$'
                    | b'&'
                    | b'\''
                    | b'('
                    | b')'
                    | b'*'
                    | b'+'
                    | b','
                    | b';'
                    | b'='
                    | b':'
                    | b'@'
                    | b'/'
            );
        if keep {
            out.push(byte as char);
        } else {
            out.push('%');
            out.push(hex_upper(byte >> 4));
            out.push(hex_upper(byte & 0x0F));
        }
    }
    out
}

fn hex_upper(nibble: u8) -> char {
    match nibble {
        0..=9 => char::from(b'0' + nibble),
        10..=15 => char::from(b'A' + (nibble - 10)),
        _ => '0',
    }
}

fn resolve_buffer_for_target(
    slot: &mut ServerSlot,
    events: &mut EventCollector,
    target: &str,
    sender: &str,
    sender_key: &NickKey,
    own_key: &NickKey,
    now: Instant,
) -> (ChannelId, bool) {
    let buffer_name = if is_channel_name(slot, target) || sender_key == own_key {
        target.to_owned()
    } else {
        sender.to_owned()
    };
    let existed = find_channel_by_name(slot, &buffer_name).is_some();
    let id = ensure_channel(slot, events, &buffer_name, now);
    (id, !existed)
}

fn advance_playback_cursor(slot: &mut ServerSlot, timestamp_ms: u64) {
    if timestamp_ms <= slot.playback_cursor_ms {
        return;
    }
    slot.playback_cursor_ms = timestamp_ms;
    if let Some(sink) = &slot.playback_cursor_sink {
        sink.store_timestamp_ms(&slot.network_label(), timestamp_ms);
    }
}

fn handle_chat_message(
    slot: &mut ServerSlot,
    events: &mut EventCollector,
    message: &OwnedMessage,
    default_kind: MessageKind,
    now: Instant,
) {
    if message.params.len() < 2 {
        return;
    }
    let target = sanitize_remote_plain(&message.params[0]);
    let raw_text = message.params[1].clone();
    let sender = message
        .prefix
        .as_deref()
        .map(|prefix| prefix_nick(Some(prefix)))
        .filter(|nick| !nick.is_empty())
        .unwrap_or_else(|| "server".to_owned());
    let mapping = slot.network.isupport.casemapping;
    let sender_key = NickKey::normalize(&sender, mapping);
    let own_key = NickKey::normalize(&slot.current_nick, mapping);

    if sender_key != own_key && slot.runtime.is_ignored_with(&sender, mapping) {
        return;
    }

    if let Some(emoji) = tag_value(&message.tags, "+draft/react") {
        if let Some(target_msgid) = reply_tag_value(&message.tags) {
            let (channel_id, _) = resolve_buffer_for_target(
                slot,
                events,
                &target,
                &sender,
                &sender_key,
                &own_key,
                now,
            );
            apply_reaction(slot, events, channel_id, &target_msgid, emoji, &sender, now);
        }
        return;
    }

    if default_kind == MessageKind::Chat && sender_key == own_key {
        if let Some(pending) = take_pending_delivery(slot, &target, &raw_text) {
            let _ = slot.network.consume_matching_echo(&target, &raw_text);
            let echo_msgid = tag_value(&message.tags, "msgid")
                .map(sanitize_remote_plain)
                .filter(|value| !value.is_empty());
            record_delivery_update(
                slot,
                pending.channel_id,
                pending.msg_id,
                DeliveryState::Sent,
                echo_msgid.clone(),
            );
            events.push(
                Event::MessageDeliveryUpdated {
                    server_id: slot.id,
                    channel_id: pending.channel_id,
                    msg_id: pending.msg_id,
                    server_msgid: echo_msgid,
                    delivery: DeliveryState::Sent,
                },
                now,
            );
            return;
        }
        if slot.network.consume_matching_echo(&target, &raw_text) {
            return;
        }
    }

    let (channel_id, _created) =
        resolve_buffer_for_target(slot, events, &target, &sender, &sender_key, &own_key, now);

    let mut text = raw_text;
    let mut kind = default_kind;
    if default_kind == MessageKind::Chat
        && text.len() >= 2
        && text.starts_with('\u{0001}')
        && text.ends_with('\u{0001}')
    {
        let inner = &text[1..text.len() - 1];
        if let Some(rest) = inner.strip_prefix("ACTION") {
            let action = rest.strip_prefix(' ').unwrap_or(rest);
            text = action.to_owned();
            kind = MessageKind::Action;
        } else {
            return;
        }
    }

    let server_time_ms = tag_value(&message.tags, "time").and_then(parse_server_time_ms);
    let timestamp_ms = server_time_ms.unwrap_or_else(now_unix_ms);
    if let Some(server_time_ms) = server_time_ms {
        advance_playback_cursor(slot, server_time_ms);
    }
    let server_msgid = tag_value(&message.tags, "msgid")
        .map(sanitize_remote_plain)
        .filter(|value| !value.is_empty());
    let reply_to = reply_tag_value(&message.tags);

    if let Some(batch_ref) = tag_value(&message.tags, "batch") {
        if slot
            .network
            .active_batches
            .get(batch_ref)
            .map(String::as_str)
            .is_some_and(|batch_type| matches!(batch_type, "chathistory" | "znc.in/playback"))
        {
            slot.history_batches
                .entry(batch_ref.to_owned())
                .or_default()
                .push(PendingHistoryMessage {
                    channel_id,
                    sender,
                    sender_key,
                    text,
                    kind,
                    server_msgid,
                    timestamp_ms,
                    reply_to,
                });
            return;
        }
    }

    let spans = match parse_formatted_with_mentions(&text, slot.theme, Some(&slot.current_nick)) {
        Ok(spans) => spans,
        Err(err) => {
            push_simple_notice(
                events,
                Some(slot.id),
                NoticeSeverity::Warning,
                "Message rejected",
                &format!("A message could not be rendered: {err}"),
                now,
            );
            return;
        }
    };

    if let Some(ref sid) = server_msgid {
        if slot
            .scrollbacks
            .get(&channel_id)
            .is_some_and(|buffer| buffer.find_by_server_msgid(sid).is_some())
        {
            return;
        }
    }

    let is_mention = kind != MessageKind::Notice
        && (spans.iter().any(|span| {
            span.kind == SpanKind::Mention
                && NickKey::normalize(span.text.trim_start_matches('@'), mapping) == own_key
        }) || slot.runtime.is_highlighted(&text));

    let prev = prev_meta_from_buffer(slot, channel_id);
    let view = build_message_view(
        slot,
        channel_id,
        sender,
        sender_key.clone(),
        spans,
        kind,
        server_msgid.clone(),
        timestamp_ms,
        reply_to.clone(),
        prev.as_ref(),
    );
    let pushed = slot
        .scrollbacks
        .entry(channel_id)
        .or_insert_with(|| ScrollbackBuffer::new(DEFAULT_MAX_MESSAGES))
        .push_back(view.clone());
    if !pushed {
        return;
    }
    slot.log_chat_message(channel_id, &view);

    let is_active = slot.active_channel == Some(channel_id);
    let own_message = sender_key == own_key;
    let (unread_delta, mention_delta) = if is_active || own_message {
        (0, 0)
    } else {
        (1, u32::from(is_mention))
    };
    if let Some(channel) = slot.network.channels.get_mut(&channel_id) {
        channel.unread_count = channel.unread_count.saturating_add(unread_delta);
        channel.mention_count = channel.mention_count.saturating_add(mention_delta);
        if let (Some(parent), Some(child)) = (reply_to.as_deref(), server_msgid.as_deref()) {
            channel.record_reply(parent, child);
        }
    }
    events.push(
        Event::MessagesAppended {
            server_id: slot.id,
            channel_id,
            messages: vec![view],
            unread_delta,
            mention_delta,
        },
        now,
    );
}

fn apply_reaction(
    slot: &mut ServerSlot,
    events: &mut EventCollector,
    channel_id: ChannelId,
    target_msgid: &str,
    emoji: &str,
    reactor_nick: &str,
    now: Instant,
) {
    let mapping = slot.network.isupport.casemapping;
    let reactor_key = NickKey::normalize(reactor_nick, mapping);
    let local_key = NickKey::normalize(&slot.current_nick, mapping);
    let target_msgid = sanitize_remote_plain(target_msgid);
    let emoji = sanitize_remote_plain(emoji);
    let Some(channel) = slot.network.channels.get_mut(&channel_id) else {
        return;
    };
    let (count, reacted_by_me) =
        channel.toggle_reaction(&target_msgid, &emoji, reactor_key, &local_key);
    events.push(
        Event::ReactionUpdated {
            server_id: slot.id,
            channel_id,
            target_msgid,
            emoji,
            count,
            reacted_by_me,
        },
        now,
    );
}

fn handle_tagmsg(
    slot: &mut ServerSlot,
    events: &mut EventCollector,
    message: &OwnedMessage,
    now: Instant,
) {
    let Some(target) = message.params.first().map(|p| sanitize_remote_plain(p)) else {
        return;
    };
    let sender = message
        .prefix
        .as_deref()
        .map(|prefix| prefix_nick(Some(prefix)))
        .filter(|nick| !nick.is_empty())
        .unwrap_or_else(|| "server".to_owned());
    let mapping = slot.network.isupport.casemapping;
    let sender_key = NickKey::normalize(&sender, mapping);
    let own_key = NickKey::normalize(&slot.current_nick, mapping);
    if sender_key != own_key && slot.runtime.is_ignored_with(&sender, mapping) {
        return;
    }
    let (channel_id, _) =
        resolve_buffer_for_target(slot, events, &target, &sender, &sender_key, &own_key, now);

    if let Some(typing_raw) = tag_value(&message.tags, "+typing") {
        let state = match typing_raw {
            "active" => Some(TypingState::Active),
            "paused" => Some(TypingState::Paused),
            "done" => Some(TypingState::Done),
            _ => None,
        };
        if let Some(state) = state {
            let now_ms = now_unix_ms();
            if let Some(channel) = slot.network.channels.get_mut(&channel_id) {
                channel.update_typing(sender_key.clone(), sender.clone(), state, now_ms);
            }
            expire_typing(slot, events, now);
        }
    }

    if let Some(emoji) = tag_value(&message.tags, "+draft/react") {
        if let Some(target_msgid) = reply_tag_value(&message.tags) {
            apply_reaction(slot, events, channel_id, &target_msgid, emoji, &sender, now);
        }
    }
}

fn expire_typing(slot: &mut ServerSlot, events: &mut EventCollector, now: Instant) {
    let now_ms = now_unix_ms();
    let channel_ids: Vec<ChannelId> = slot.network.channels.keys().copied().collect();
    for channel_id in channel_ids {
        let some_list = slot
            .network
            .channels
            .get_mut(&channel_id)
            .map(|channel| channel.expire_and_list_typers(now_ms));
        let Some(list) = some_list else {
            continue;
        };
        let changed = slot
            .typer_snapshots
            .get(&channel_id)
            .map_or(!list.is_empty(), |previous| previous != &list);
        if changed {
            slot.typer_snapshots.insert(channel_id, list.clone());
            events.push(
                Event::TypingUpdated {
                    server_id: slot.id,
                    channel_id,
                    active_typers: list,
                },
                now,
            );
        }
    }
}

fn handle_batch(
    slot: &mut ServerSlot,
    events: &mut EventCollector,
    message: &OwnedMessage,
    now: Instant,
) {
    let Some(reference_arg) = message.params.first() else {
        return;
    };
    if let Some(reference) = reference_arg.strip_prefix('+') {
        let batch_type = message.params.get(1).cloned().unwrap_or_default();
        slot.network.start_batch(reference.to_owned(), batch_type);
    } else if let Some(reference) = reference_arg.strip_prefix('-') {
        let ended = slot.network.end_batch(reference);
        if ended
            .as_deref()
            .is_some_and(|batch_type| matches!(batch_type, "chathistory" | "znc.in/playback"))
        {
            flush_history_batch(slot, events, reference, now);
        } else {
            slot.history_batches.remove(reference);
        }
    }
}

fn flush_history_batch(
    slot: &mut ServerSlot,
    events: &mut EventCollector,
    batch_ref: &str,
    now: Instant,
) {
    let Some(pending) = slot.history_batches.remove(batch_ref) else {
        return;
    };
    let mut grouped: BTreeMap<ChannelId, Vec<PendingHistoryMessage>> = BTreeMap::new();
    for item in pending {
        grouped.entry(item.channel_id).or_default().push(item);
    }
    for (channel_id, items) in grouped {
        let raw_count = items.len();
        let mut views = Vec::with_capacity(raw_count);
        let mut prev: Option<PrevMeta> = None;
        let mut seen_msgids: HashSet<String> = HashSet::new();
        let mut seen_messages: HashSet<(u64, String, String)> = slot
            .scrollbacks
            .get(&channel_id)
            .map(|buffer| {
                buffer
                    .iter()
                    .map(|message| {
                        (
                            message.timestamp_ms,
                            message.sender_key.as_str().to_owned(),
                            plain_text(&message.spans),
                        )
                    })
                    .collect()
            })
            .unwrap_or_default();
        for item in items {
            if let Some(ref sid) = item.server_msgid {
                if !seen_msgids.insert(sid.clone()) {
                    continue;
                }
                if slot
                    .scrollbacks
                    .get(&channel_id)
                    .is_some_and(|buffer| buffer.find_by_server_msgid(sid).is_some())
                {
                    continue;
                }
            }
            let spans = match parse_formatted_with_mentions(
                &item.text,
                slot.theme,
                Some(&slot.current_nick),
            ) {
                Ok(spans) => spans,
                Err(err) => {
                    push_simple_notice(
                        events,
                        Some(slot.id),
                        NoticeSeverity::Warning,
                        "History message rejected",
                        &format!("A history message could not be rendered: {err}"),
                        now,
                    );
                    continue;
                }
            };
            let fingerprint = (
                item.timestamp_ms,
                item.sender_key.as_str().to_owned(),
                plain_text(&spans),
            );
            if !seen_messages.insert(fingerprint) {
                continue;
            }
            let view = build_message_view(
                slot,
                channel_id,
                item.sender,
                item.sender_key,
                spans,
                item.kind,
                item.server_msgid,
                item.timestamp_ms,
                item.reply_to,
                prev.as_ref(),
            );
            prev = Some(PrevMeta {
                sender_key: view.sender_key.clone(),
                timestamp_ms: view.timestamp_ms,
                kind: view.kind,
                reply_to: view.reply_to.clone(),
            });
            views.push(view);
        }
        let pending_request = slot.pending_history.remove(&channel_id);
        let inserted = if views.is_empty() {
            0
        } else {
            slot.scrollbacks
                .entry(channel_id)
                .or_insert_with(|| ScrollbackBuffer::new(DEFAULT_MAX_MESSAGES))
                .prepend_history(views.clone())
        };
        if views.is_empty() && pending_request.is_none() {
            continue;
        }
        let has_more_before = match pending_request {
            Some(request) => raw_count >= request.limit,
            None => !views.is_empty(),
        };
        let read_marker = slot
            .network
            .channels
            .get(&channel_id)
            .and_then(|channel| channel.read_marker);
        events.push(
            Event::HistoryWindowLoaded {
                server_id: slot.id,
                channel_id,
                messages: if inserted > 0 { views } else { Vec::new() },
                has_more_before,
                read_marker,
            },
            now,
        );
    }
}

fn handle_join(
    slot: &mut ServerSlot,
    events: &mut EventCollector,
    message: &OwnedMessage,
    now: Instant,
) {
    let Some(channel_name) = message.params.first().map(|p| sanitize_remote_plain(p)) else {
        return;
    };
    let sender = prefix_nick(message.prefix.as_deref());
    if sender.is_empty() {
        return;
    }
    let mapping = slot.network.isupport.casemapping;
    let sender_key = NickKey::normalize(&sender, mapping);
    let own_key = NickKey::normalize(&slot.current_nick, mapping);
    let isupport = slot.network.isupport.clone();
    if sender_key == own_key {
        let channel_id = ensure_channel(slot, events, &channel_name, now);
        let mut added = Vec::new();
        if let Some(channel) = slot.network.channels.get_mut(&channel_id) {
            channel.joined = true;
            channel
                .members
                .entry(sender_key.clone())
                .or_insert_with(|| {
                    let member = ChannelMember {
                        key: sender_key.clone(),
                        nick: sender.clone(),
                        modes: BTreeSet::new(),
                        is_away: false,
                        account: None,
                    };
                    added.push(member_view_with(&isupport, &member));
                    member
                });
        }
        if !added.is_empty() {
            events.push(
                Event::MembersDelta {
                    server_id: slot.id,
                    channel_id,
                    added,
                    removed: Vec::new(),
                    updated: Vec::new(),
                },
                now,
            );
        }
        emit_channel_list(slot, events, now);
    } else if let Some(channel_id) = find_channel_by_name(slot, &channel_name) {
        let mut added = Vec::new();
        if let Some(channel) = slot.network.channels.get_mut(&channel_id) {
            channel
                .members
                .entry(sender_key.clone())
                .or_insert_with(|| {
                    let member = ChannelMember {
                        key: sender_key.clone(),
                        nick: sender.clone(),
                        modes: BTreeSet::new(),
                        is_away: false,
                        account: None,
                    };
                    added.push(member_view_with(&isupport, &member));
                    member
                });
        }
        if !added.is_empty() {
            events.push(
                Event::MembersDelta {
                    server_id: slot.id,
                    channel_id,
                    added,
                    removed: Vec::new(),
                    updated: Vec::new(),
                },
                now,
            );
            emit_channel_list(slot, events, now);
            push_system_event(
                slot,
                events,
                channel_id,
                &sender,
                &format!("{sender} joined the channel"),
                SystemEventKind::Join,
                None,
                now,
            );
        }
    }
}

fn handle_part(
    slot: &mut ServerSlot,
    events: &mut EventCollector,
    message: &OwnedMessage,
    now: Instant,
) {
    let Some(channel_name) = message.params.first().map(|p| sanitize_remote_plain(p)) else {
        return;
    };
    let sender = prefix_nick(message.prefix.as_deref());
    if sender.is_empty() {
        return;
    }
    let mapping = slot.network.isupport.casemapping;
    let sender_key = NickKey::normalize(&sender, mapping);
    let own_key = NickKey::normalize(&slot.current_nick, mapping);
    let Some(channel_id) = find_channel_by_name(slot, &channel_name) else {
        return;
    };
    if sender_key == own_key {
        remove_channel(slot, channel_id);
        events.push(
            Event::MembersDelta {
                server_id: slot.id,
                channel_id,
                added: Vec::new(),
                removed: vec![sender_key],
                updated: Vec::new(),
            },
            now,
        );
        emit_channel_list(slot, events, now);
    } else {
        let removed = slot
            .network
            .channels
            .get_mut(&channel_id)
            .is_some_and(|channel| channel.members.remove(&sender_key).is_some());
        if removed {
            let reason = message
                .params
                .get(1)
                .map(|param| sanitize_remote_plain(param))
                .filter(|value| !value.is_empty());
            let text = match &reason {
                Some(reason) => format!("{sender} left the channel ({reason})"),
                None => format!("{sender} left the channel"),
            };
            push_system_event(
                slot,
                events,
                channel_id,
                &sender,
                &text,
                SystemEventKind::Part,
                reason,
                now,
            );
            events.push(
                Event::MembersDelta {
                    server_id: slot.id,
                    channel_id,
                    added: Vec::new(),
                    removed: vec![sender_key],
                    updated: Vec::new(),
                },
                now,
            );
            emit_channel_list(slot, events, now);
        }
    }
}

fn handle_quit(
    slot: &mut ServerSlot,
    events: &mut EventCollector,
    message: &OwnedMessage,
    now: Instant,
) {
    let sender = prefix_nick(message.prefix.as_deref());
    if sender.is_empty() {
        return;
    }
    let mapping = slot.network.isupport.casemapping;
    let sender_key = NickKey::normalize(&sender, mapping);
    let mut removals = Vec::new();
    for channel in slot.network.channels.values_mut() {
        if channel.members.remove(&sender_key).is_some() {
            removals.push(channel.id);
        }
    }
    let changed = !removals.is_empty();
    let reason = message
        .params
        .first()
        .map(|param| sanitize_remote_plain(param))
        .filter(|value| !value.is_empty());
    let text = match &reason {
        Some(reason) => format!("{sender} quit ({reason})"),
        None => format!("{sender} quit"),
    };
    for channel_id in removals {
        push_system_event(
            slot,
            events,
            channel_id,
            &sender,
            &text,
            SystemEventKind::Quit,
            reason.clone(),
            now,
        );
        events.push(
            Event::MembersDelta {
                server_id: slot.id,
                channel_id,
                added: Vec::new(),
                removed: vec![sender_key.clone()],
                updated: Vec::new(),
            },
            now,
        );
    }
    if changed {
        emit_channel_list(slot, events, now);
    }
}

fn handle_nick(
    slot: &mut ServerSlot,
    events: &mut EventCollector,
    message: &OwnedMessage,
    now: Instant,
) {
    let Some(new_nick) = message.params.first().map(|p| sanitize_remote_plain(p)) else {
        return;
    };
    let old_nick = prefix_nick(message.prefix.as_deref());
    if old_nick.is_empty() || new_nick.is_empty() {
        return;
    }
    let mapping = slot.network.isupport.casemapping;
    let old_key = NickKey::normalize(&old_nick, mapping);
    let new_key = NickKey::normalize(&new_nick, mapping);
    let own_key = NickKey::normalize(&slot.current_nick, mapping);
    if old_key == own_key {
        slot.current_nick = new_nick.clone();
        if let ConnectionState::Registered { casemapping, .. } = slot.network.connection.clone() {
            set_connection_state(
                slot,
                events,
                now,
                ConnectionState::Registered {
                    current_nick: new_nick.clone(),
                    casemapping,
                },
            );
        }
    }
    let isupport = slot.network.isupport.clone();
    let mut updates: Vec<(ChannelId, MemberView)> = Vec::new();
    for channel in slot.network.channels.values_mut() {
        if let Some(mut member) = channel.members.remove(&old_key) {
            member.key = new_key.clone();
            member.nick = new_nick.clone();
            updates.push((channel.id, member_view_with(&isupport, &member)));
            channel.members.insert(new_key.clone(), member);
        }
    }
    for (channel_id, view) in updates {
        events.push(
            Event::MembersDelta {
                server_id: slot.id,
                channel_id,
                added: Vec::new(),
                removed: Vec::new(),
                updated: vec![view],
            },
            now,
        );
        push_system_event(
            slot,
            events,
            channel_id,
            &old_nick,
            &format!("{old_nick} changed nickname to {new_nick}"),
            SystemEventKind::Nick,
            Some(new_nick.clone()),
            now,
        );
    }
}

fn handle_mode(
    slot: &mut ServerSlot,
    events: &mut EventCollector,
    message: &OwnedMessage,
    now: Instant,
) {
    let Some(target) = message.params.first().cloned() else {
        return;
    };
    let Some(channel_id) = find_channel_by_name(slot, &target) else {
        return;
    };
    let Some(mode_token) = message.params.get(1).cloned() else {
        return;
    };
    let mapping = slot.network.isupport.casemapping;
    let isupport = slot.network.isupport.clone();
    let mut sign = '+';
    let mut arg_idx = 2usize;
    let mut updated_members = Vec::new();
    let mut channel_changed = false;
    let Some(channel) = slot.network.channels.get_mut(&channel_id) else {
        return;
    };
    for mode_char in mode_token.chars() {
        if mode_char == '+' {
            sign = '+';
            continue;
        }
        if mode_char == '-' {
            sign = '-';
            continue;
        }
        if let Some((mode, _)) = isupport
            .prefixes
            .iter()
            .find(|(prefix_mode, _)| *prefix_mode == mode_char)
        {
            let Some(nick) = message
                .params
                .get(arg_idx)
                .map(|p| sanitize_remote_plain(p))
            else {
                continue;
            };
            arg_idx = arg_idx.saturating_add(1);
            let key = NickKey::normalize(&nick, mapping);
            if let Some(member) = channel.members.get_mut(&key) {
                if sign == '+' {
                    member.modes.insert(*mode);
                } else {
                    member.modes.remove(mode);
                }
                updated_members.push(member_view_with(&isupport, member));
            }
        } else {
            if sign == '+' {
                channel.modes.insert(mode_char);
            } else {
                channel.modes.remove(&mode_char);
            }
            channel_changed = true;
        }
    }
    if !updated_members.is_empty() {
        events.push(
            Event::MembersDelta {
                server_id: slot.id,
                channel_id,
                added: Vec::new(),
                removed: Vec::new(),
                updated: updated_members,
            },
            now,
        );
    }
    if channel_changed {
        emit_channel_list(slot, events, now);
    }
    let setter = {
        let nick = prefix_nick(message.prefix.as_deref());
        if nick.is_empty() {
            STATUS_SENDER.to_owned()
        } else {
            nick
        }
    };
    let mode_spec = message
        .params
        .iter()
        .skip(1)
        .map(|param| sanitize_remote_plain(param))
        .filter(|param| !param.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    if !mode_spec.is_empty() {
        push_system_event(
            slot,
            events,
            channel_id,
            &setter,
            &format!("{setter} set mode {mode_spec}"),
            SystemEventKind::Mode,
            Some(mode_spec),
            now,
        );
    }
}

fn handle_topic(
    slot: &mut ServerSlot,
    events: &mut EventCollector,
    message: &OwnedMessage,
    now: Instant,
) {
    let Some(channel_name) = message.params.first().map(|p| sanitize_remote_plain(p)) else {
        return;
    };
    let Some(topic) = message.params.get(1).map(|p| sanitize_remote_text(p)) else {
        return;
    };
    let Some(channel_id) = find_channel_by_name(slot, &channel_name) else {
        return;
    };
    let spans = match parse_formatted(&topic, slot.theme) {
        Ok(spans) => spans,
        Err(err) => {
            push_simple_notice(
                events,
                Some(slot.id),
                NoticeSeverity::Warning,
                "Topic rejected",
                &format!("The channel topic could not be rendered: {err}"),
                now,
            );
            return;
        }
    };
    let set_by = message
        .prefix
        .as_deref()
        .map(|prefix| prefix_nick(Some(prefix)));
    if let Some(channel) = slot.network.channels.get_mut(&channel_id) {
        channel.topic = Some(topic.clone());
        channel.topic_set_by = set_by.clone();
    }
    events.push(
        Event::TopicChanged {
            server_id: slot.id,
            channel_id,
            topic_spans: spans,
            set_by: set_by.clone(),
        },
        now,
    );
    let setter = set_by
        .filter(|nick| !nick.is_empty())
        .unwrap_or_else(|| STATUS_SENDER.to_owned());
    let text = if topic.is_empty() {
        format!("{setter} cleared the topic")
    } else {
        format!("{setter} changed the topic to: {topic}")
    };
    push_system_event(
        slot,
        events,
        channel_id,
        &setter,
        &text,
        SystemEventKind::Topic,
        Some(topic),
        now,
    );
}

fn handle_topic_numeric(
    slot: &mut ServerSlot,
    events: &mut EventCollector,
    message: &OwnedMessage,
    now: Instant,
) {
    let Some(channel_name) = message.params.get(1).map(|p| sanitize_remote_plain(p)) else {
        return;
    };
    let Some(topic) = message.params.get(2).map(|p| sanitize_remote_text(p)) else {
        return;
    };
    let Some(channel_id) = find_channel_by_name(slot, &channel_name) else {
        return;
    };
    let spans = match parse_formatted(&topic, slot.theme) {
        Ok(spans) => spans,
        Err(_) => return,
    };
    let set_by = slot
        .network
        .channels
        .get(&channel_id)
        .and_then(|channel| channel.topic_set_by.clone());
    if let Some(channel) = slot.network.channels.get_mut(&channel_id) {
        channel.topic = Some(topic);
    }
    events.push(
        Event::TopicChanged {
            server_id: slot.id,
            channel_id,
            topic_spans: spans,
            set_by,
        },
        now,
    );
}

fn handle_topic_who_numeric(
    slot: &mut ServerSlot,
    events: &mut EventCollector,
    message: &OwnedMessage,
    now: Instant,
) {
    let Some(channel_name) = message.params.get(1).cloned() else {
        return;
    };
    let Some(setter) = message.params.get(2).map(|p| sanitize_remote_plain(p)) else {
        return;
    };
    let Some(channel_id) = find_channel_by_name(slot, &channel_name) else {
        return;
    };
    let topic = slot
        .network
        .channels
        .get_mut(&channel_id)
        .and_then(|channel| {
            channel.topic_set_by = Some(setter.clone());
            channel.topic.clone()
        });
    if let Some(topic) = topic {
        if let Ok(spans) = parse_formatted(&topic, slot.theme) {
            events.push(
                Event::TopicChanged {
                    server_id: slot.id,
                    channel_id,
                    topic_spans: spans,
                    set_by: Some(setter),
                },
                now,
            );
        }
    }
}

fn handle_kick(
    slot: &mut ServerSlot,
    events: &mut EventCollector,
    message: &OwnedMessage,
    now: Instant,
) {
    let Some(channel_name) = message.params.first().map(|p| sanitize_remote_plain(p)) else {
        return;
    };
    let Some(victim) = message.params.get(1).map(|p| sanitize_remote_plain(p)) else {
        return;
    };
    let Some(channel_id) = find_channel_by_name(slot, &channel_name) else {
        return;
    };
    let mapping = slot.network.isupport.casemapping;
    let victim_key = NickKey::normalize(&victim, mapping);
    let own_key = NickKey::normalize(&slot.current_nick, mapping);
    let reason = message
        .params
        .get(2)
        .map(|p| sanitize_remote_plain(p))
        .filter(|value| !value.is_empty());
    let kicker = {
        let nick = prefix_nick(message.prefix.as_deref());
        if nick.is_empty() {
            STATUS_SENDER.to_owned()
        } else {
            nick
        }
    };
    let kick_text = match &reason {
        Some(reason) => format!("{kicker} kicked {victim} from {channel_name} ({reason})"),
        None => format!("{kicker} kicked {victim} from {channel_name}"),
    };
    push_system_event(
        slot,
        events,
        channel_id,
        &kicker,
        &kick_text,
        SystemEventKind::Kick,
        reason.clone(),
        now,
    );
    if victim_key == own_key {
        let body = match &reason {
            Some(reason) => format!("You were kicked from {channel_name}: {reason}"),
            None => format!("You were kicked from {channel_name}"),
        };
        push_simple_notice(
            events,
            Some(slot.id),
            NoticeSeverity::Error,
            "Kicked from channel",
            &body,
            now,
        );
        remove_channel(slot, channel_id);
        events.push(
            Event::MembersDelta {
                server_id: slot.id,
                channel_id,
                added: Vec::new(),
                removed: vec![victim_key],
                updated: Vec::new(),
            },
            now,
        );
        emit_channel_list(slot, events, now);
    } else {
        let removed = slot
            .network
            .channels
            .get_mut(&channel_id)
            .is_some_and(|channel| channel.members.remove(&victim_key).is_some());
        if removed {
            events.push(
                Event::MembersDelta {
                    server_id: slot.id,
                    channel_id,
                    added: Vec::new(),
                    removed: vec![victim_key],
                    updated: Vec::new(),
                },
                now,
            );
            emit_channel_list(slot, events, now);
        }
    }
}

fn handle_away(
    slot: &mut ServerSlot,
    events: &mut EventCollector,
    message: &OwnedMessage,
    now: Instant,
) {
    let sender = prefix_nick(message.prefix.as_deref());
    if sender.is_empty() {
        return;
    }
    let mapping = slot.network.isupport.casemapping;
    let sender_key = NickKey::normalize(&sender, mapping);
    let is_away = message
        .params
        .first()
        .is_some_and(|reason| !reason.is_empty());
    let isupport = slot.network.isupport.clone();
    let mut updates: Vec<(ChannelId, MemberView)> = Vec::new();
    for channel in slot.network.channels.values_mut() {
        if let Some(member) = channel.members.get_mut(&sender_key) {
            if member.is_away != is_away {
                member.is_away = is_away;
                updates.push((channel.id, member_view_with(&isupport, member)));
            }
        }
    }
    for (channel_id, view) in updates {
        events.push(
            Event::MembersDelta {
                server_id: slot.id,
                channel_id,
                added: Vec::new(),
                removed: Vec::new(),
                updated: vec![view],
            },
            now,
        );
    }
}

/// Handles WHOIS reply numerics (`301`, `311`, `312`, `313`, `317`, `318`).
///
/// Returns `true` when the numeric belonged to an in-flight WHOIS query and
/// was consumed. The accumulated fields are surfaced as one readable
/// `UserFriendlyNotice` when the server ends the query with `318`.
fn handle_whois_away_numeric(
    slot: &mut ServerSlot,
    _events: &mut EventCollector,
    params: &[String],
    _now: Instant,
) -> bool {
    let mapping = slot.network.isupport.casemapping;
    let Some(raw_target) = params.get(1).map(|value| sanitize_remote_plain(value)) else {
        return false;
    };
    if raw_target.is_empty() {
        return false;
    }
    let key = NickKey::normalize(&raw_target, mapping);
    let Some(accum) = slot.whois.as_mut() else {
        return false;
    };
    if accum.key != key {
        return false;
    }
    let message = params
        .get(2)
        .map(|value| sanitize_remote_plain(value))
        .unwrap_or_default();
    accum.away = Some(message);
    true
}

fn handle_whois_numeric(
    slot: &mut ServerSlot,
    events: &mut EventCollector,
    command: &str,
    params: &[String],
    now: Instant,
) -> bool {
    let mapping = slot.network.isupport.casemapping;
    let Some(raw_target) = params.get(1).map(|value| sanitize_remote_plain(value)) else {
        return false;
    };
    if raw_target.is_empty() {
        return false;
    }
    let key = NickKey::normalize(&raw_target, mapping);

    if command == "318" {
        let matches = slot.whois.as_ref().is_some_and(|accum| accum.key == key);
        if !matches {
            return false;
        }
        if let Some(accum) = slot.whois.take() {
            let body = format_whois_body(&accum);
            push_simple_notice(
                events,
                Some(slot.id),
                NoticeSeverity::Info,
                &format!("WHOIS {}", accum.nick),
                &body,
                now,
            );
        }
        return true;
    }

    let matches_target = slot.whois.as_ref().is_some_and(|accum| accum.key == key);
    if !matches_target {
        // Only start accumulating on the first WHOIS reply; stray numerics
        // outside a WHOIS query keep the legacy status handling.
        if !matches!(command, "311" | "312" | "313" | "317") {
            return false;
        }
        slot.whois = Some(WhoisAccum::new(key, raw_target.clone()));
    }
    let Some(accum) = slot.whois.as_mut() else {
        return false;
    };
    match command {
        "311" => {
            accum.nick = raw_target;
            accum.user = params
                .get(2)
                .map(|value| sanitize_remote_plain(value))
                .filter(|value| !value.is_empty());
            accum.host = params
                .get(3)
                .map(|value| sanitize_remote_plain(value))
                .filter(|value| !value.is_empty());
            let realname = params
                .get(5)
                .or_else(|| params.last())
                .map(|value| sanitize_remote_plain(value))
                .filter(|value| !value.is_empty());
            accum.realname = realname;
        }
        "312" => {
            accum.server = params
                .get(2)
                .map(|value| sanitize_remote_plain(value))
                .filter(|value| !value.is_empty());
            accum.server_info = params
                .get(3)
                .map(|value| sanitize_remote_plain(value))
                .filter(|value| !value.is_empty());
        }
        "313" => {
            accum.operator = true;
        }
        "317" => {
            accum.idle_secs = params
                .get(2)
                .and_then(|value| value.trim().parse::<u64>().ok());
        }
        _ => {}
    }
    true
}

fn format_whois_body(accum: &WhoisAccum) -> String {
    let mut lines = Vec::new();
    lines.push(format!("Nick: {}", accum.nick));
    match (&accum.user, &accum.host) {
        (Some(user), Some(host)) => lines.push(format!("User: {user}@{host}")),
        (Some(user), None) => lines.push(format!("User: {user}")),
        (None, Some(host)) => lines.push(format!("Host: {host}")),
        (None, None) => {}
    }
    if let Some(realname) = &accum.realname {
        lines.push(format!("Real name: {realname}"));
    }
    match (&accum.server, &accum.server_info) {
        (Some(server), Some(info)) => lines.push(format!("Server: {server} ({info})")),
        (Some(server), None) => lines.push(format!("Server: {server}")),
        (None, Some(info)) => lines.push(format!("Server: {info}")),
        (None, None) => {}
    }
    if accum.operator {
        lines.push("Operator: yes".to_owned());
    }
    if let Some(idle) = accum.idle_secs {
        lines.push(format!("Idle: {idle} s"));
    }
    if let Some(away) = &accum.away {
        if away.is_empty() {
            lines.push("Away: yes".to_owned());
        } else {
            lines.push(format!("Away: {away}"));
        }
    }
    lines.join("\n")
}

fn handle_names_reply(
    slot: &mut ServerSlot,
    events: &mut EventCollector,
    message: &OwnedMessage,
    now: Instant,
) {
    let channel_name = find_names_channel(slot, &message.params);
    let Some(channel_name) = channel_name.map(|name| sanitize_remote_plain(&name)) else {
        return;
    };
    let Some(names) = message.params.last().cloned() else {
        return;
    };
    if names == channel_name {
        return;
    }
    let channel_id = ensure_channel(slot, events, &channel_name, now);
    let mapping = slot.network.isupport.casemapping;
    let prefixes = slot.network.isupport.prefixes.clone();
    let existing = slot
        .network
        .channels
        .get(&channel_id)
        .map(|channel| channel.members.clone())
        .unwrap_or_default();
    let accumulated = slot.names_accum.entry(channel_id).or_default();
    for token in names.split_whitespace() {
        let mut modes = BTreeSet::new();
        let mut rest = token;
        while let Some(first) = rest.chars().next() {
            let Some((mode, _)) = prefixes.iter().find(|(_, prefix)| *prefix == first) else {
                break;
            };
            modes.insert(*mode);
            rest = &rest[first.len_utf8()..];
        }
        if rest.is_empty() {
            continue;
        }
        let rest = sanitize_remote_plain(rest);
        if rest.is_empty() {
            continue;
        }
        let key = NickKey::normalize(&rest, mapping);
        let is_away = existing
            .get(&key)
            .map(|member| member.is_away)
            .unwrap_or(false);
        accumulated.insert(
            key.clone(),
            ChannelMember {
                key,
                nick: rest.clone(),
                modes,
                is_away,
                account: existing
                    .get_key_value(&NickKey::normalize(&rest, mapping))
                    .and_then(|(_, member)| member.account.clone()),
            },
        );
    }
}

fn find_names_channel(slot: &ServerSlot, params: &[String]) -> Option<String> {
    let isupport = &slot.network.isupport;
    for param in params {
        if is_channel_name_with(isupport, param) {
            return Some(param.clone());
        }
    }
    params.get(1).cloned()
}

fn handle_names_end(
    slot: &mut ServerSlot,
    events: &mut EventCollector,
    message: &OwnedMessage,
    now: Instant,
) {
    let Some(channel_name) = message
        .params
        .get(1)
        .map(|p| sanitize_remote_plain(p))
        .or_else(|| {
            message
                .params
                .iter()
                .find(|param| is_channel_name(slot, param))
                .map(|p| sanitize_remote_plain(p))
        })
    else {
        return;
    };
    let Some(channel_id) = find_channel_by_name(slot, &channel_name) else {
        return;
    };
    let new_members = slot.names_accum.remove(&channel_id).unwrap_or_default();
    let old_members = slot
        .network
        .channels
        .get(&channel_id)
        .map(|channel| channel.members.clone())
        .unwrap_or_default();
    let isupport = slot.network.isupport.clone();
    let mut added = Vec::new();
    let mut updated = Vec::new();
    for (key, member) in &new_members {
        match old_members.get(key) {
            None => added.push(member_view_with(&isupport, member)),
            Some(previous)
                if previous.modes != member.modes
                    || previous.is_away != member.is_away
                    || previous.nick != member.nick =>
            {
                updated.push(member_view_with(&isupport, member));
            }
            Some(_) => {}
        }
    }
    let mut removed = Vec::new();
    for key in old_members.keys() {
        if !new_members.contains_key(key) {
            removed.push(key.clone());
        }
    }
    if let Some(channel) = slot.network.channels.get_mut(&channel_id) {
        channel.members = new_members;
    }
    if !added.is_empty() || !removed.is_empty() || !updated.is_empty() {
        events.push(
            Event::MembersDelta {
                server_id: slot.id,
                channel_id,
                added,
                removed,
                updated,
            },
            now,
        );
        emit_channel_list(slot, events, now);
    }
}

fn handle_send_message(
    slot: &mut ServerSlot,
    events: &mut EventCollector,
    channel_id: ChannelId,
    text: &str,
    reply_to: Option<&str>,
    now: Instant,
) {
    let Some(target) = slot
        .network
        .channels
        .get(&channel_id)
        .map(|channel| channel.name.clone())
    else {
        push_simple_notice(
            events,
            Some(slot.id),
            NoticeSeverity::Warning,
            "Unknown channel",
            "Cannot send a message to an unknown channel.",
            now,
        );
        return;
    };
    send_text_to_target(slot, events, channel_id, &target, text, reply_to, None, now);
}

fn resolve_reply_source(
    slot: &ServerSlot,
    channel_id: ChannelId,
    reply_to: &str,
) -> Option<ChatMessageView> {
    let buffer = slot.scrollbacks.get(&channel_id)?;
    if let Some(view) = buffer.find_by_server_msgid(reply_to) {
        return Some(view.clone());
    }
    let local_id = reply_to.parse::<u64>().ok()?;
    buffer.get_by_id(MsgId(local_id)).cloned()
}

fn quote_prefix_from_source(source: &ChatMessageView) -> String {
    let mut clean = String::new();
    for ch in plain_text(&source.spans).chars() {
        if ch.is_control() {
            if !clean.ends_with(' ') {
                clean.push(' ');
            }
        } else {
            clean.push(ch);
        }
    }
    let collapsed = clean.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut chars = collapsed.chars();
    let mut snippet: String = chars.by_ref().take(MAX_QUOTE_TEXT_CHARS).collect();
    if chars.next().is_some() {
        snippet.push('\u{2026}');
    }
    format!("> {}: {}", source.sender.trim(), snippet)
}

#[allow(clippy::too_many_arguments)]
fn send_text_to_target(
    slot: &mut ServerSlot,
    events: &mut EventCollector,
    channel_id: ChannelId,
    target: &str,
    text: &str,
    reply_to: Option<&str>,
    forced_kind: Option<MessageKind>,
    now: Instant,
) {
    if !is_registered(slot) {
        push_simple_notice(
            events,
            Some(slot.id),
            NoticeSeverity::Warning,
            "Not connected",
            "Messages can only be sent while connected to a registered server.",
            now,
        );
        return;
    }
    if is_status_channel_id(channel_id) {
        push_simple_notice(
            events,
            Some(slot.id),
            NoticeSeverity::Warning,
            "Cannot message status buffer",
            "The server status buffer is read-only.",
            now,
        );
        return;
    }
    if validate_wire_token(target).is_err() {
        push_simple_notice(
            events,
            Some(slot.id),
            NoticeSeverity::Warning,
            "Invalid target",
            "The destination contains characters that cannot be sent over IRC.",
            now,
        );
        return;
    }
    if text.len() > MAX_FORMAT_INPUT_LEN {
        push_simple_notice(
            events,
            Some(slot.id),
            NoticeSeverity::Warning,
            "Message is too long",
            &format!(
                "Message length {} exceeds the maximum of {} bytes.",
                text.len(),
                MAX_FORMAT_INPUT_LEN
            ),
            now,
        );
        return;
    }
    if let Some(reply) = reply_to {
        if validate_wire_token(reply).is_err() {
            push_simple_notice(
                events,
                Some(slot.id),
                NoticeSeverity::Warning,
                "Invalid reply target",
                "The reply target contains characters that cannot be sent over IRC.",
                now,
            );
            return;
        }
    }
    // `+draft/reply` carries a server `msgid`. When the capability is not
    // negotiated (or the caller only knows the local MsgId), fall back to an
    // IRC-style quote line (`> nick: text`) sent as ordinary text.
    let reply_cap = slot.cap.is_enabled("draft/reply");
    let reply_source = reply_to.and_then(|reply| resolve_reply_source(slot, channel_id, reply));
    let tag_target: Option<String> = match reply_to {
        Some(reply) if reply_cap => match &reply_source {
            Some(source) if source.server_msgid.as_deref() != Some(reply) => None,
            _ => Some(reply.to_owned()),
        },
        _ => None,
    };
    let quoted_text = if reply_to.is_some() && tag_target.is_none() {
        reply_source
            .as_ref()
            .map(|source| format!("{}\n{}", quote_prefix_from_source(source), text))
    } else {
        None
    };
    let effective_text = quoted_text.as_deref().unwrap_or(text);
    let quote_parts = usize::from(quoted_text.is_some());
    let linelen = slot.network.isupport.linelen.max(512);
    let is_action = matches!(forced_kind, Some(MessageKind::Action));
    if slot.runtime.long_message_mode == LongMessageMode::Block {
        let reply_overhead = tag_target
            .as_ref()
            .map(|reply| format!("@+draft/reply={} ", escape_tag_value(reply)).len())
            .unwrap_or(0);
        let action_overhead = if is_action {
            "\u{0001}ACTION \u{0001}".len()
        } else {
            0
        };
        let max_wire = linelen
            .saturating_sub(reply_overhead)
            .saturating_sub(action_overhead)
            .max(64);
        let fixed_overhead = PREFIX_OVERHEAD
            .saturating_add("PRIVMSG ".len())
            .saturating_add(target.len())
            .saturating_add(" :".len())
            .saturating_add("\r\n".len());
        let max_payload = max_wire.saturating_sub(fixed_overhead);
        let longest_line = effective_text.split('\n').map(str::len).max().unwrap_or(0);
        if max_payload == 0 || longest_line > max_payload {
            push_simple_notice(
                events,
                Some(slot.id),
                NoticeSeverity::Warning,
                "Message is too long",
                &format!(
                    "Message length {} bytes exceeds the {} byte limit for this network.",
                    longest_line, max_payload
                ),
                now,
            );
            return;
        }
    }
    let mut first_chunk = true;
    let mut views = Vec::new();
    let mut total_parts = 0usize;

    for line in effective_text.split('\n') {
        if line.is_empty() {
            continue;
        }
        if validate_wire_token(line).is_err() {
            push_simple_notice(
                events,
                Some(slot.id),
                NoticeSeverity::Warning,
                "Message rejected",
                "The message contains forbidden control characters.",
                now,
            );
            return;
        }
        let reply_tag = if first_chunk {
            tag_target
                .as_ref()
                .map(|reply| format!("@+draft/reply={} ", escape_tag_value(reply)))
        } else {
            None
        };
        let action_overhead = if is_action {
            "\u{0001}ACTION \u{0001}".len()
        } else {
            0
        };
        let reply_overhead = reply_tag.as_ref().map_or(0, String::len);
        let max_wire = linelen
            .saturating_sub(reply_overhead)
            .saturating_sub(action_overhead)
            .max(64);
        let chunks = match split_for_wire(target, line, PREFIX_OVERHEAD, max_wire) {
            Ok(chunks) => chunks,
            Err(_) => {
                push_simple_notice(
                    events,
                    Some(slot.id),
                    NoticeSeverity::Warning,
                    "Message could not be split",
                    "The message does not fit into a single IRC line.",
                    now,
                );
                continue;
            }
        };
        for chunk in chunks {
            let is_first = first_chunk;
            first_chunk = false;
            let tag_prefix = if is_first {
                tag_target
                    .as_ref()
                    .map(|reply| format!("@+draft/reply={} ", escape_tag_value(reply)))
                    .unwrap_or_default()
            } else {
                String::new()
            };
            let wire_text = if is_action {
                format!("\u{0001}ACTION {chunk}\u{0001}")
            } else {
                chunk.to_owned()
            };
            let wire_line = format!("{tag_prefix}PRIVMSG {target} :{wire_text}");
            let spans =
                match parse_formatted_with_mentions(chunk, slot.theme, Some(&slot.current_nick)) {
                    Ok(spans) => spans,
                    Err(err) => {
                        push_simple_notice(
                            events,
                            Some(slot.id),
                            NoticeSeverity::Warning,
                            "Message rejected",
                            &format!("The message could not be rendered: {err}"),
                            now,
                        );
                        continue;
                    }
                };
            if !try_enqueue_line(slot, events, &wire_line, now) {
                continue;
            }
            total_parts += 1;
            slot.network
                .record_pending_echo(target.to_owned(), wire_text.clone());
            let own_nick = slot.current_nick.clone();
            let own_key = NickKey::normalize(&own_nick, slot.network.isupport.casemapping);
            let display_kind = if is_action {
                MessageKind::Action
            } else {
                MessageKind::Chat
            };
            // In quote-fallback mode every emitted line belongs to the reply
            // (quote line + reply text), so both stay linked in local threads.
            let view_reply = if quote_parts > 0 || is_first {
                reply_to.map(str::to_owned)
            } else {
                None
            };
            let timestamp_ms = now_unix_ms();
            let prev = prev_meta_from_buffer(slot, channel_id);
            let mut view = build_message_view(
                slot,
                channel_id,
                own_nick,
                own_key,
                spans,
                display_kind,
                None,
                timestamp_ms,
                view_reply,
                prev.as_ref(),
            );
            let expects_echo = slot.cap.is_enabled("echo-message");
            let delivery = if expects_echo {
                DeliveryState::Pending
            } else {
                DeliveryState::Sent
            };
            view.delivery = Some(delivery);
            let view_id = view.id;
            let _ = slot
                .scrollbacks
                .entry(channel_id)
                .or_insert_with(|| ScrollbackBuffer::new(DEFAULT_MAX_MESSAGES))
                .push_back(view.clone());
            if expects_echo {
                slot.pending_deliveries.push(PendingDelivery {
                    channel_id,
                    target: target.to_owned(),
                    wire_text: wire_text.clone(),
                    msg_id: view_id,
                    sent_at: now,
                });
            }
            slot.log_chat_message(channel_id, &view);
            views.push(view);
        }
    }
    if !views.is_empty() {
        events.push(
            Event::MessagesAppended {
                server_id: slot.id,
                channel_id,
                messages: views,
                unread_delta: 0,
                mention_delta: 0,
            },
            now,
        );
    }
    if total_parts > 1 + quote_parts {
        // EN fallback text; localization is owned by TASK-10.01.
        push_simple_notice(
            events,
            Some(slot.id),
            NoticeSeverity::Info,
            "Message split",
            &format!("Message was split into {total_parts} parts."),
            now,
        );
    }
}

fn take_pending_delivery(
    slot: &mut ServerSlot,
    target: &str,
    wire_text: &str,
) -> Option<PendingDelivery> {
    let index = slot.pending_deliveries.iter().position(|pending| {
        pending.target.eq_ignore_ascii_case(target)
            && (pending.wire_text == wire_text
                || pending.wire_text.trim_end() == wire_text.trim_end())
    })?;
    Some(slot.pending_deliveries.remove(index))
}

fn record_delivery_update(
    slot: &mut ServerSlot,
    channel_id: ChannelId,
    msg_id: MsgId,
    delivery: DeliveryState,
    server_msgid: Option<String>,
) {
    slot.delivery_updates
        .insert((channel_id, msg_id), (delivery, server_msgid));
}

fn fail_pending_deliveries_for_target(
    slot: &mut ServerSlot,
    events: &mut EventCollector,
    target: &str,
    now: Instant,
) -> usize {
    let mut failed = Vec::new();
    slot.pending_deliveries.retain(|pending| {
        if pending.target.eq_ignore_ascii_case(target) {
            failed.push(pending.clone());
            false
        } else {
            true
        }
    });
    for pending in &failed {
        let _ = slot
            .network
            .consume_matching_echo(&pending.target, &pending.wire_text);
        record_delivery_update(
            slot,
            pending.channel_id,
            pending.msg_id,
            DeliveryState::Failed,
            None,
        );
        events.push(
            Event::MessageDeliveryUpdated {
                server_id: slot.id,
                channel_id: pending.channel_id,
                msg_id: pending.msg_id,
                server_msgid: None,
                delivery: DeliveryState::Failed,
            },
            now,
        );
    }
    failed.len()
}

fn fail_all_pending_deliveries(
    slot: &mut ServerSlot,
    events: &mut EventCollector,
    now: Instant,
) -> usize {
    let failed = std::mem::take(&mut slot.pending_deliveries);
    for pending in &failed {
        let _ = slot
            .network
            .consume_matching_echo(&pending.target, &pending.wire_text);
        record_delivery_update(
            slot,
            pending.channel_id,
            pending.msg_id,
            DeliveryState::Failed,
            None,
        );
        events.push(
            Event::MessageDeliveryUpdated {
                server_id: slot.id,
                channel_id: pending.channel_id,
                msg_id: pending.msg_id,
                server_msgid: None,
                delivery: DeliveryState::Failed,
            },
            now,
        );
    }
    failed.len()
}

fn take_expired_pending(pending: &mut Vec<PendingDelivery>, now: Instant) -> Vec<PendingDelivery> {
    let mut expired = Vec::new();
    pending.retain(|item| {
        if now.saturating_duration_since(item.sent_at) >= PENDING_DELIVERY_TIMEOUT {
            expired.push(item.clone());
            false
        } else {
            true
        }
    });
    expired
}

fn expire_pending_deliveries(slot: &mut ServerSlot, events: &mut EventCollector, now: Instant) {
    let expired = take_expired_pending(&mut slot.pending_deliveries, now);
    if expired.is_empty() {
        return;
    }
    let mut targets = BTreeSet::new();
    for pending in &expired {
        let _ = slot
            .network
            .consume_matching_echo(&pending.target, &pending.wire_text);
        record_delivery_update(
            slot,
            pending.channel_id,
            pending.msg_id,
            DeliveryState::Failed,
            None,
        );
        events.push(
            Event::MessageDeliveryUpdated {
                server_id: slot.id,
                channel_id: pending.channel_id,
                msg_id: pending.msg_id,
                server_msgid: None,
                delivery: DeliveryState::Failed,
            },
            now,
        );
        targets.insert(pending.target.clone());
    }
    for target in targets {
        push_simple_notice(
            events,
            Some(slot.id),
            NoticeSeverity::Error,
            "Message delivery timed out",
            &format!("No delivery confirmation was received for a message to {target}."),
            now,
        );
    }
}

fn split_for_wire<'a>(
    target: &str,
    text: &'a str,
    prefix_overhead: usize,
    max_wire_len: usize,
) -> Result<Vec<&'a str>, ProtoError> {
    let needs_grapheme_care = text.contains('\u{200D}')
        || text.contains('\u{FE0F}')
        || text.contains('\u{FE0E}')
        || text.chars().any(is_combining);
    if !needs_grapheme_care {
        return split_privmsg(target, text, prefix_overhead, max_wire_len);
    }
    validate_wire_token(target)?;
    validate_wire_token(text)?;
    let fixed_overhead = prefix_overhead
        .saturating_add("PRIVMSG ".len())
        .saturating_add(target.len())
        .saturating_add(" :".len())
        .saturating_add("\r\n".len());
    let max_payload = max_wire_len.saturating_sub(fixed_overhead);
    if max_payload == 0 {
        return Err(ProtoError::LineTooLong {
            actual: fixed_overhead,
            max: max_wire_len,
        });
    }
    if text.is_empty() {
        return Ok(vec![""]);
    }
    let mut chunks = Vec::new();
    let mut remaining = text;
    while !remaining.is_empty() {
        if remaining.len() <= max_payload {
            chunks.push(remaining);
            break;
        }
        let mut split_at = max_payload;
        while split_at > 0 && !remaining.is_char_boundary(split_at) {
            split_at -= 1;
        }
        if split_at == 0 {
            if let Some(ch) = remaining.chars().next() {
                split_at = ch.len_utf8();
            } else {
                break;
            }
        } else {
            split_at = adjust_grapheme_boundary(remaining, split_at);
            if let Some(ws) = remaining[..split_at].rfind(' ') {
                if ws > 0 {
                    split_at = ws;
                }
            }
        }
        chunks.push(&remaining[..split_at]);
        remaining = remaining[split_at..].trim_start_matches(' ');
    }
    Ok(chunks)
}

fn adjust_grapheme_boundary(input: &str, mut split_at: usize) -> usize {
    while split_at > 0 {
        let prev_ch = input[..split_at].chars().next_back();
        let next_ch = input[split_at..].chars().next();
        let splits_cluster = match (prev_ch, next_ch) {
            (_, Some('\u{200D}')) => true,
            (Some('\u{200D}'), _) => true,
            (_, Some('\u{FE0F}' | '\u{FE0E}')) => true,
            (_, Some(ch)) if ('\u{1F3FB}'..='\u{1F3FF}').contains(&ch) => true,
            (_, Some(ch)) if is_combining(ch) => true,
            _ => false,
        };
        if !splits_cluster {
            return split_at;
        }
        let step = prev_ch.map(char::len_utf8).unwrap_or(1);
        if split_at <= step {
            break;
        }
        split_at -= step;
    }
    if split_at == 0 {
        input.chars().next().map(char::len_utf8).unwrap_or(0).max(1)
    } else {
        split_at
    }
}

fn is_combining(ch: char) -> bool {
    matches!(
        u32::from(ch),
        0x0300..=0x036F | 0x1AB0..=0x1AFF | 0x1DC0..=0x1DFF | 0x20D0..=0x20FF | 0xFE20..=0xFE2F
    )
}

fn handle_join_channel(
    slot: &mut ServerSlot,
    events: &mut EventCollector,
    name: &str,
    key: Option<&str>,
    now: Instant,
) {
    if !is_registered(slot) {
        push_simple_notice(
            events,
            Some(slot.id),
            NoticeSeverity::Warning,
            "Not connected",
            "Join a server before joining channels.",
            now,
        );
        return;
    }
    if name.is_empty() {
        push_simple_notice(
            events,
            Some(slot.id),
            NoticeSeverity::Warning,
            "Missing channel name",
            "Use /join #channel to join a channel.",
            now,
        );
        return;
    }
    if validate_wire_token(name).is_err() {
        push_simple_notice(
            events,
            Some(slot.id),
            NoticeSeverity::Warning,
            "Invalid channel name",
            "The channel name contains characters that cannot be sent over IRC.",
            now,
        );
        return;
    }
    if let Some(key) = key {
        if validate_wire_token(key).is_err() {
            push_simple_notice(
                events,
                Some(slot.id),
                NoticeSeverity::Warning,
                "Invalid channel key",
                "The channel key contains characters that cannot be sent over IRC.",
                now,
            );
            return;
        }
    }
    let existed = find_channel_by_name(slot, name).is_some();
    let channel_id = ensure_channel(slot, events, name, now);
    if let Some(channel) = slot.network.channels.get_mut(&channel_id) {
        channel.joined = true;
    }
    if slot.active_channel.is_none() {
        slot.active_channel = Some(channel_id);
    }
    if existed {
        emit_channel_list(slot, events, now);
    }
    let line = match key {
        Some(key) if !key.is_empty() => format!("JOIN {name} {key}"),
        _ => format!("JOIN {name}"),
    };
    let _ = try_enqueue_line(slot, events, &line, now);
}

/// Sends `LIST [filter]` if connected, valid, and outside the 5 s throttle.
fn handle_list_request(
    slot: &mut ServerSlot,
    events: &mut EventCollector,
    filter: Option<&str>,
    now: Instant,
) {
    if !is_registered(slot) {
        push_simple_notice(
            events,
            Some(slot.id),
            NoticeSeverity::Warning,
            "Not connected",
            "Channel lists can only be requested while connected to a server.",
            now,
        );
        return;
    }
    let filter = filter
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty());
    if let Some(filter) = filter.as_deref() {
        if validate_wire_token(filter).is_err() || filter.chars().any(char::is_control) {
            push_simple_notice(
                events,
                Some(slot.id),
                NoticeSeverity::Warning,
                "Invalid list filter",
                "The channel filter contains characters that cannot be sent over IRC.",
                now,
            );
            return;
        }
    }
    if let Some(last) = slot.last_list_at {
        if now.saturating_duration_since(last) < LIST_THROTTLE {
            if !slot.channel_list_cache.is_empty() {
                emit_cached_channel_list(slot, events, filter.as_deref(), now);
                return;
            }
            push_simple_notice(
                events,
                Some(slot.id),
                NoticeSeverity::Warning,
                "List throttled",
                "Please wait a few seconds before requesting the channel list again.",
                now,
            );
            return;
        }
    }
    if !slot.channel_list_cache.is_empty() {
        emit_cached_channel_list(slot, events, filter.as_deref(), now);
    }
    let line = match filter {
        Some(filter) => format!("LIST {filter}"),
        None => "LIST".to_owned(),
    };
    if try_enqueue_line(slot, events, &line, now) {
        slot.last_list_at = Some(now);
        slot.pending_list = Some(PendingChannelList {
            dirty: Vec::new(),
            truncated: false,
            started_at: now,
            last_entry_at: now,
            last_flush_at: now,
            is_background: false,
        });
    }
}

/// Immediately emits matching entries from the persistent per-server channel cache.
fn emit_cached_channel_list(
    slot: &ServerSlot,
    events: &mut EventCollector,
    filter: Option<&str>,
    now: Instant,
) {
    let needle = filter.map(|f| f.trim().to_ascii_lowercase());
    let channels: Vec<ChannelListEntry> = slot
        .channel_list_cache
        .values()
        .filter(|entry| match needle.as_deref() {
            Some(q) if !q.is_empty() => {
                entry.name.to_ascii_lowercase().contains(q)
                    || entry.topic.to_ascii_lowercase().contains(q)
            }
            _ => true,
        })
        .cloned()
        .collect();
    if channels.is_empty() {
        return;
    }
    let truncated = slot.channel_list_cache.len() >= MAX_LIST_ENTRIES;
    events.push(
        Event::ChannelListResults {
            server_id: slot.id,
            channels,
            done: slot.pending_list.is_none(),
            truncated,
        },
        now,
    );
}

/// Accumulates one `322 RPL_LIST` entry into the per-server cache using upsert.
fn handle_list_entry(slot: &mut ServerSlot, params: &[String], now: Instant) {
    let channel = params
        .get(1)
        .map(|value| sanitize_remote_plain(value))
        .unwrap_or_default();
    if channel.is_empty() {
        return;
    }
    let user_count = params
        .get(2)
        .and_then(|value| value.trim().parse::<u32>().ok())
        .unwrap_or(0);
    let topic = params
        .get(3)
        .map(|value| sanitize_remote_plain(value))
        .unwrap_or_default();
    let topic = truncate_utf8(&topic, MAX_LIST_TOPIC_BYTES);
    let name = truncate_utf8(&channel, 256);
    let key = name.to_ascii_lowercase();

    let pending = slot.pending_list.get_or_insert_with(|| PendingChannelList {
        dirty: Vec::new(),
        truncated: false,
        started_at: now,
        last_entry_at: now,
        last_flush_at: now,
        is_background: true,
    });
    pending.last_entry_at = now;

    if let Some(existing) = slot.channel_list_cache.get_mut(&key) {
        if existing.user_count != user_count || existing.topic != topic {
            existing.user_count = user_count;
            existing.topic = topic;
            pending.dirty.push(existing.clone());
        }
        return;
    }

    if slot.channel_list_cache.len() >= MAX_LIST_ENTRIES {
        pending.truncated = true;
        return;
    }

    let entry = ChannelListEntry {
        name,
        user_count,
        topic,
    };
    slot.channel_list_cache.insert(key, entry.clone());
    pending.dirty.push(entry);
}

/// Emits remaining dirty entries and finalizes the list on `323 RPL_LISTEND`.
fn handle_list_end(slot: &mut ServerSlot, events: &mut EventCollector, now: Instant) {
    let Some(pending) = slot.pending_list.take() else {
        return;
    };
    let count = slot.channel_list_cache.len();
    events.push(
        Event::ChannelListResults {
            server_id: slot.id,
            channels: pending.dirty,
            done: true,
            truncated: pending.truncated,
        },
        now,
    );
    if !pending.is_background {
        push_status_message(
            slot,
            events,
            &format!("Channel list loaded: {count} channels."),
            now,
        );
    }
}

/// Streams incremental `LIST` deltas and finishes after idle or max-duration ceilings.
fn expire_channel_list(slot: &mut ServerSlot, events: &mut EventCollector, now: Instant) {
    let Some(pending) = slot.pending_list.as_mut() else {
        return;
    };

    // Stream dirty deltas while a large LIST is still actively arriving.
    let should_flush = !pending.dirty.is_empty()
        && (pending.dirty.len() >= LIST_FLUSH_BATCH
            || now.saturating_duration_since(pending.last_flush_at) >= LIST_FLUSH_INTERVAL);
    if should_flush {
        let batch = std::mem::take(&mut pending.dirty);
        let truncated = pending.truncated;
        pending.last_flush_at = now;
        events.push(
            Event::ChannelListResults {
                server_id: slot.id,
                channels: batch,
                done: false,
                truncated,
            },
            now,
        );
    }

    let idle_expired = now.saturating_duration_since(pending.last_entry_at) >= LIST_TIMEOUT;
    let max_expired = now.saturating_duration_since(pending.started_at) >= LIST_MAX_DURATION;
    if !idle_expired && !max_expired {
        return;
    }

    let pending = slot.pending_list.take();
    let Some(pending) = pending else {
        return;
    };
    if !pending.dirty.is_empty() || !slot.channel_list_cache.is_empty() || pending.is_background {
        events.push(
            Event::ChannelListResults {
                server_id: slot.id,
                channels: pending.dirty,
                done: true,
                truncated: pending.truncated,
            },
            now,
        );
        return;
    }
    push_simple_notice(
        events,
        Some(slot.id),
        NoticeSeverity::Warning,
        "Channel list unavailable",
        "The server did not respond to the channel list request in time.",
        now,
    );
    push_status_message(slot, events, "Channel list request timed out.", now);
}

fn handle_part_channel(
    slot: &mut ServerSlot,
    events: &mut EventCollector,
    channel_id: Option<ChannelId>,
    reason: Option<&str>,
    now: Instant,
) {
    if !is_registered(slot) {
        push_simple_notice(
            events,
            Some(slot.id),
            NoticeSeverity::Warning,
            "Not connected",
            "A channel can only be left while connected to a server.",
            now,
        );
        return;
    }
    let channel_id = channel_id.or(slot.active_channel);
    let Some(channel_id) = channel_id else {
        push_simple_notice(
            events,
            Some(slot.id),
            NoticeSeverity::Warning,
            "No active channel",
            "Select a channel before using /part.",
            now,
        );
        return;
    };
    if is_status_channel_id(channel_id) {
        push_simple_notice(
            events,
            Some(slot.id),
            NoticeSeverity::Info,
            "Status buffer cannot be closed",
            "The server status buffer is always available and cannot be parted.",
            now,
        );
        return;
    }
    let Some(name) = slot
        .network
        .channels
        .get(&channel_id)
        .map(|channel| channel.name.clone())
    else {
        return;
    };
    if !is_channel_name(slot, &name) {
        // Private-message buffers are local views; closing one never sends PART.
        remove_channel(slot, channel_id);
        emit_channel_list(slot, events, now);
        return;
    }
    if validate_wire_token(&name).is_err() {
        return;
    }
    let line = match reason {
        Some(text) if !text.is_empty() => {
            format!("PART {name} :{}", sanitize_line_fragment(text))
        }
        _ => format!("PART {name}"),
    };
    let _ = try_enqueue_line(slot, events, &line, now);
}

fn handle_slash_command(
    slot: &mut ServerSlot,
    events: &mut EventCollector,
    runtime: &mut CoordinatorRuntime,
    channel_id: Option<ChannelId>,
    raw_input: &str,
    now: Instant,
) -> Option<Vec<String>> {
    let parsed = match parse_slash_command(raw_input) {
        Ok(parsed) => parsed,
        Err(err) => {
            let body = match err {
                SlashCommandError::NotACommand => "Slash commands must start with '/'.".to_owned(),
                SlashCommandError::EmptyCommand => {
                    "Type /help to list the available commands.".to_owned()
                }
                SlashCommandError::UnknownCommand(name) => {
                    format!("Unknown command /{name}. Type /help to list the available commands.")
                }
                SlashCommandError::MissingArgument { command, arg } => {
                    format!("/{command} requires an argument: {arg}.")
                }
            };
            push_simple_notice(
                events,
                Some(slot.id),
                NoticeSeverity::Warning,
                "Slash command error",
                &body,
                now,
            );
            return None;
        }
    };

    match parsed {
        SlashCommand::Join { channel, key } => {
            handle_join_channel(slot, events, &channel, key.as_deref(), now);
        }
        SlashCommand::Part { channel, reason } => {
            let target_id = match channel {
                Some(name) => find_channel_by_name(slot, &name),
                None => channel_id.or(slot.active_channel),
            };
            handle_part_channel(slot, events, target_id, reason.as_deref(), now);
        }
        SlashCommand::Msg { target, text } => {
            if !is_registered(slot) {
                push_simple_notice(
                    events,
                    Some(slot.id),
                    NoticeSeverity::Warning,
                    "Not connected",
                    "Messages can only be sent while connected to a server.",
                    now,
                );
                return None;
            }
            if validate_wire_token(&target).is_err() {
                push_simple_notice(
                    events,
                    Some(slot.id),
                    NoticeSeverity::Warning,
                    "Invalid target",
                    "The destination contains characters that cannot be sent over IRC.",
                    now,
                );
                return None;
            }
            let existed = find_channel_by_name(slot, &target).is_some();
            let target_id = ensure_channel(slot, events, &target, now);
            if !existed {
                emit_channel_list(slot, events, now);
            }
            send_text_to_target(slot, events, target_id, &target, &text, None, None, now);
        }
        SlashCommand::Query { target } => {
            if validate_wire_token(&target).is_err() {
                push_simple_notice(
                    events,
                    Some(slot.id),
                    NoticeSeverity::Warning,
                    "Invalid target",
                    "The destination contains characters that cannot be sent over IRC.",
                    now,
                );
                return None;
            }
            let existed = find_channel_by_name(slot, &target).is_some();
            let target_id = ensure_channel(slot, events, &target, now);
            let latest = slot
                .scrollbacks
                .get(&target_id)
                .and_then(|buffer| buffer.iter_rev().next())
                .map(|message| message.id);
            slot.active_channel = Some(target_id);
            if let Some(channel) = slot.network.channels.get_mut(&target_id) {
                channel.unread_count = 0;
                channel.mention_count = 0;
                if let Some(latest) = latest {
                    channel.mark_read(latest);
                }
            }
            if existed {
                emit_channel_list(slot, events, now);
            }
        }
        SlashCommand::Ignore { nick } => {
            return handle_ignore_change(slot, events, &nick, true, now);
        }
        SlashCommand::Unignore { nick } => {
            return handle_ignore_change(slot, events, &nick, false, now);
        }
        SlashCommand::Ban { target, mask } => {
            if !is_registered(slot) {
                push_simple_notice(
                    events,
                    Some(slot.id),
                    NoticeSeverity::Warning,
                    "Not connected",
                    "Ban commands can only be sent while connected to a server.",
                    now,
                );
                return None;
            }
            let (channel_name, ban_mask) = if is_channel_name(slot, &target) {
                let resolved = find_channel_by_name(slot, &target)
                    .and_then(|id| slot.network.channels.get(&id))
                    .map(|channel| channel.name.clone())
                    .unwrap_or_else(|| target.clone());
                (resolved, mask)
            } else {
                let active_id = channel_id.or(slot.active_channel);
                let Some(active_id) = active_id else {
                    push_simple_notice(
                        events,
                        Some(slot.id),
                        NoticeSeverity::Warning,
                        "No active channel",
                        "Select a channel before using /ban.",
                        now,
                    );
                    return None;
                };
                let active_name = slot
                    .network
                    .channels
                    .get(&active_id)
                    .map(|channel| channel.name.clone())?;
                if !is_channel_name(slot, &active_name) {
                    push_simple_notice(
                        events,
                        Some(slot.id),
                        NoticeSeverity::Warning,
                        "No active channel",
                        "Select a channel before using /ban.",
                        now,
                    );
                    return None;
                }
                (active_name, Some(mask.unwrap_or_else(|| target.clone())))
            };
            if validate_wire_token(&channel_name).is_err()
                || ban_mask
                    .as_deref()
                    .is_some_and(|value| value.is_empty() || validate_wire_token(value).is_err())
            {
                push_simple_notice(
                    events,
                    Some(slot.id),
                    NoticeSeverity::Warning,
                    "Invalid ban command",
                    "The ban command contains characters that cannot be sent over IRC.",
                    now,
                );
                return None;
            }
            let channel_id = find_channel_by_name(slot, &channel_name);
            let authorized = channel_id.is_some_and(|id| own_nick_is_operator(slot, id));
            if !authorized {
                push_simple_notice(
                    events,
                    Some(slot.id),
                    NoticeSeverity::Warning,
                    "Permission denied",
                    "You need operator status (+o) to ban users on this channel.",
                    now,
                );
                return None;
            }
            let line = match ban_mask {
                Some(mask) => format!("MODE {channel_name} +b {mask}"),
                None => format!("MODE {channel_name} +b"),
            };
            let _ = try_enqueue_line(slot, events, &line, now);
        }
        SlashCommand::List { filter } => {
            handle_list_request(slot, events, filter.as_deref(), now);
        }
        SlashCommand::Raw { line } | SlashCommand::Quote { line } => {
            if !is_registered(slot) {
                push_simple_notice(
                    events,
                    Some(slot.id),
                    NoticeSeverity::Warning,
                    "Not connected",
                    "Raw IRC lines can only be sent while connected to a server.",
                    now,
                );
                return None;
            }
            let trimmed = line.trim();
            if trimmed.is_empty()
                || validate_wire_token(trimmed).is_err()
                || trimmed.chars().any(char::is_control)
            {
                push_simple_notice(
                    events,
                    Some(slot.id),
                    NoticeSeverity::Warning,
                    "Invalid raw IRC line",
                    "Raw lines must not contain CR, LF, NUL or other control characters.",
                    now,
                );
                return None;
            }
            push_simple_notice(
                events,
                Some(slot.id),
                NoticeSeverity::Warning,
                "Raw IRC line",
                "Sending a raw IRC line bypasses normal client validation.",
                now,
            );
            let _ = try_enqueue_line(slot, events, trimmed, now);
        }
        SlashCommand::Notice { target, text } => {
            if !is_registered(slot) {
                push_simple_notice(
                    events,
                    Some(slot.id),
                    NoticeSeverity::Warning,
                    "Not connected",
                    "Notices can only be sent while connected to a server.",
                    now,
                );
                return None;
            }
            let target = target.trim();
            let text = text.trim();
            if target.is_empty()
                || text.is_empty()
                || validate_wire_token(target).is_err()
                || validate_wire_token(text).is_err()
                || target.chars().any(char::is_control)
                || text.chars().any(char::is_control)
            {
                push_simple_notice(
                    events,
                    Some(slot.id),
                    NoticeSeverity::Warning,
                    "Invalid notice",
                    "The notice contains control characters or characters that cannot be sent over IRC.",
                    now,
                );
                return None;
            }
            let line = format!("NOTICE {target} :{text}");
            let _ = try_enqueue_line(slot, events, &line, now);
        }
        SlashCommand::Me { action } => {
            let target_id = channel_id.or(slot.active_channel);
            let Some(target_id) = target_id else {
                push_simple_notice(
                    events,
                    Some(slot.id),
                    NoticeSeverity::Warning,
                    "No active channel",
                    "Select a channel before using /me.",
                    now,
                );
                return None;
            };
            let target = slot
                .network
                .channels
                .get(&target_id)
                .map(|channel| channel.name.clone())?;
            send_text_to_target(
                slot,
                events,
                target_id,
                &target,
                &action,
                None,
                Some(MessageKind::Action),
                now,
            );
        }
        SlashCommand::Nick { new_nick } => {
            if validate_wire_token(&new_nick).is_err() {
                push_simple_notice(
                    events,
                    Some(slot.id),
                    NoticeSeverity::Warning,
                    "Invalid nickname",
                    "The nickname contains characters that cannot be sent over IRC.",
                    now,
                );
                return None;
            }
            let _ = try_enqueue_line(slot, events, &format!("NICK {new_nick}"), now);
        }
        SlashCommand::Topic { new_topic } => {
            let target_id = channel_id.or(slot.active_channel);
            let Some(target_id) = target_id else {
                push_simple_notice(
                    events,
                    Some(slot.id),
                    NoticeSeverity::Warning,
                    "No active channel",
                    "Select a channel before using /topic.",
                    now,
                );
                return None;
            };
            let channel_name = slot
                .network
                .channels
                .get(&target_id)
                .map(|channel| channel.name.clone())?;
            let line = match new_topic {
                Some(topic) if !topic.is_empty() => {
                    format!("TOPIC {channel_name} :{}", sanitize_line_fragment(&topic))
                }
                _ => format!("TOPIC {channel_name}"),
            };
            let _ = try_enqueue_line(slot, events, &line, now);
        }
        SlashCommand::Away { message } => {
            let line = match message {
                Some(text) if !text.is_empty() => {
                    format!("AWAY :{}", sanitize_line_fragment(&text))
                }
                _ => "AWAY".to_owned(),
            };
            let _ = try_enqueue_line(slot, events, &line, now);
        }
        SlashCommand::Back => {
            let _ = try_enqueue_line(slot, events, "AWAY", now);
        }
        SlashCommand::Whois { nick } => {
            if validate_wire_token(&nick).is_err() {
                push_simple_notice(
                    events,
                    Some(slot.id),
                    NoticeSeverity::Warning,
                    "Invalid nickname",
                    "The nickname contains characters that cannot be sent over IRC.",
                    now,
                );
                return None;
            }
            let _ = try_enqueue_line(slot, events, &format!("WHOIS {nick}"), now);
        }
        SlashCommand::Kick { nick, reason } => {
            let target_id = channel_id.or(slot.active_channel);
            let Some(target_id) = target_id else {
                push_simple_notice(
                    events,
                    Some(slot.id),
                    NoticeSeverity::Warning,
                    "No active channel",
                    "Select a channel before using /kick.",
                    now,
                );
                return None;
            };
            let channel_name = slot
                .network
                .channels
                .get(&target_id)
                .map(|channel| channel.name.clone())?;
            if validate_wire_token(&nick).is_err() {
                return None;
            }
            let line = match reason {
                Some(text) if !text.is_empty() => format!(
                    "KICK {channel_name} {nick} :{}",
                    sanitize_line_fragment(&text)
                ),
                _ => format!("KICK {channel_name} {nick}"),
            };
            let _ = try_enqueue_line(slot, events, &line, now);
        }
        SlashCommand::Mode { target, modes } => {
            if validate_wire_token(&target).is_err() || validate_wire_token(&modes).is_err() {
                push_simple_notice(
                    events,
                    Some(slot.id),
                    NoticeSeverity::Warning,
                    "Invalid mode command",
                    "The mode command contains characters that cannot be sent over IRC.",
                    now,
                );
                return None;
            }
            let _ = try_enqueue_line(slot, events, &format!("MODE {target} {modes}"), now);
        }
        SlashCommand::Quit { reason } => {
            begin_disconnect(slot, events, runtime, reason, now);
        }
        SlashCommand::Clear => {
            let target_id = channel_id.or(slot.active_channel);
            let Some(target_id) = target_id else {
                push_simple_notice(
                    events,
                    Some(slot.id),
                    NoticeSeverity::Info,
                    "Nothing to clear",
                    "There is no active buffer to clear.",
                    now,
                );
                return None;
            };
            slot.scrollbacks
                .insert(target_id, ScrollbackBuffer::new(DEFAULT_MAX_MESSAGES));
            slot.pending_history.remove(&target_id);
            let read_marker = slot
                .network
                .channels
                .get(&target_id)
                .and_then(|channel| channel.read_marker);
            events.push(
                Event::HistoryWindowLoaded {
                    server_id: slot.id,
                    channel_id: target_id,
                    messages: Vec::new(),
                    has_more_before: false,
                    read_marker,
                },
                now,
            );
        }
        SlashCommand::Help { command } => {
            if let Some(command) = command {
                if let Some(detail) = help_detail(&command) {
                    push_simple_notice(
                        events,
                        Some(slot.id),
                        NoticeSeverity::Info,
                        "Help",
                        detail,
                        now,
                    );
                } else {
                    let body = format!(
                        "Unknown command /{command}. Type /help to list the available commands."
                    );
                    push_simple_notice(
                        events,
                        Some(slot.id),
                        NoticeSeverity::Warning,
                        "Slash command error",
                        &body,
                        now,
                    );
                }
            } else {
                let body = help_lines().join("\n");
                push_simple_notice(
                    events,
                    Some(slot.id),
                    NoticeSeverity::Info,
                    "Help",
                    &body,
                    now,
                );
            }
        }
    }
    None
}

fn handle_ignore_change(
    slot: &mut ServerSlot,
    events: &mut EventCollector,
    nick: &str,
    is_ignore: bool,
    now: Instant,
) -> Option<Vec<String>> {
    if validate_wire_token(nick).is_err() {
        push_simple_notice(
            events,
            Some(slot.id),
            NoticeSeverity::Warning,
            "Invalid nickname",
            "The nickname contains characters that cannot be sent over IRC.",
            now,
        );
        return None;
    }
    let mapping = slot.network.isupport.casemapping;
    if is_ignore {
        let own_key = NickKey::normalize(&slot.current_nick, mapping);
        let target_key = NickKey::normalize(nick, mapping);
        if !slot.current_nick.is_empty() && target_key == own_key {
            push_simple_notice(
                events,
                Some(slot.id),
                NoticeSeverity::Warning,
                "Cannot ignore yourself",
                "Ignoring your own nickname is not allowed.",
                now,
            );
            return None;
        }
    }
    let entry = normalize_ignore_entry(nick, mapping)?;
    let mut list = slot.runtime.ignored.clone();
    if is_ignore {
        let already = list.iter().any(|existing| {
            normalize_ignore_entry(existing, mapping).as_deref() == Some(entry.as_str())
        });
        if !already {
            list.push(entry);
        }
        list = normalize_ignored_with(&list, mapping);
        let body = if already {
            format!("{nick} is already ignored. {}", format_ignored_list(&list))
        } else {
            format!("Ignoring {nick}. {}", format_ignored_list(&list))
        };
        push_simple_notice(
            events,
            Some(slot.id),
            NoticeSeverity::Info,
            "Ignored users",
            &body,
            now,
        );
        return if already { None } else { Some(list) };
    }
    let removed = list.iter().any(|existing| {
        normalize_ignore_entry(existing, mapping).as_deref() == Some(entry.as_str())
    });
    list.retain(|existing| {
        normalize_ignore_entry(existing, mapping).as_deref() != Some(entry.as_str())
    });
    let body = if removed {
        list = normalize_ignored_with(&list, mapping);
        format!("No longer ignoring {nick}. {}", format_ignored_list(&list))
    } else {
        format!(
            "{nick} is not ignored. {}",
            format_ignored_list(&slot.runtime.ignored)
        )
    };
    push_simple_notice(
        events,
        Some(slot.id),
        NoticeSeverity::Info,
        "Ignored users",
        &body,
        now,
    );
    if removed { Some(list) } else { None }
}

fn own_nick_is_operator(slot: &ServerSlot, channel_id: ChannelId) -> bool {
    let mapping = slot.network.isupport.casemapping;
    let own_key = NickKey::normalize(&slot.current_nick, mapping);
    let Some(channel) = slot.network.channels.get(&channel_id) else {
        return false;
    };
    let Some(member) = channel.members.get(&own_key) else {
        return false;
    };
    let prefixes = &slot.network.isupport.prefixes;
    match prefixes.iter().position(|(mode, _)| *mode == 'o') {
        Some(op_index) => prefixes
            .iter()
            .take(op_index.saturating_add(1))
            .any(|(mode, _)| member.modes.contains(mode)),
        None => member.modes.contains(&'o'),
    }
}

fn handle_history_window(
    slot: &mut ServerSlot,
    events: &mut EventCollector,
    channel_id: ChannelId,
    anchor: Option<MsgId>,
    limit: usize,
    now: Instant,
) {
    let limit = limit.min(MAX_HISTORY_LIMIT);
    let read_marker = slot
        .network
        .channels
        .get(&channel_id)
        .and_then(|channel| channel.read_marker);
    if limit == 0 {
        events.push(
            Event::HistoryWindowLoaded {
                server_id: slot.id,
                channel_id,
                messages: Vec::new(),
                has_more_before: false,
                read_marker,
            },
            now,
        );
        return;
    }

    let mut messages = Vec::new();
    let mut has_more_before = false;
    let mut anchor_found = false;
    let mut just_hydrated = false;
    match anchor {
        Some(anchor_id) => {
            if let Some(buffer) = slot.scrollbacks.get(&channel_id) {
                anchor_found = buffer.get_by_id(anchor_id).is_some();
                if anchor_found {
                    let before = limit / 2;
                    let after = limit.saturating_sub(before.saturating_add(1));
                    let window = buffer.window_around(anchor_id, before, after);
                    messages = window.messages;
                    has_more_before = window.has_more_before;
                }
            }
        }
        None => {
            if let Some(buffer) = slot.scrollbacks.get(&channel_id) {
                let window = buffer.latest_window(limit);
                messages = window.messages;
                has_more_before = window.has_more_before;
            }
            just_hydrated = slot.hydrated_logs.insert(channel_id);
            if just_hydrated {
                let target = slot
                    .network
                    .channels
                    .get(&channel_id)
                    .map(|ch| ch.name.clone());
                let network = slot
                    .config
                    .profile_id
                    .clone()
                    .unwrap_or_else(|| format!("server-{}", slot.id.0));
                let lines = target
                    .as_deref()
                    .and_then(|t| {
                        slot.log_sink
                            .as_ref()
                            .map(|s| s.load_recent(&network, t, DEFAULT_MAX_MESSAGES))
                    })
                    .unwrap_or_default();
                if !lines.is_empty() {
                    let mapping = slot.network.isupport.casemapping;
                    let live_existing = slot
                        .scrollbacks
                        .get(&channel_id)
                        .map(|buf| buf.latest_window(DEFAULT_MAX_MESSAGES).messages)
                        .unwrap_or_default();
                    let live_keys: HashSet<(u64, String, String)> = live_existing
                        .iter()
                        .map(|m| {
                            let plain: String = m.spans.iter().map(|s| s.text.as_str()).collect();
                            (m.timestamp_ms, m.sender.clone(), plain)
                        })
                        .collect();
                    let mut hydrated_buf = ScrollbackBuffer::new(DEFAULT_MAX_MESSAGES);
                    for line in lines {
                        if let Some((ts_ms, sender, kind, text)) = parse_log_line(&line) {
                            if !live_keys.is_empty()
                                && live_keys.contains(&(ts_ms, sender.clone(), text.clone()))
                            {
                                continue;
                            }
                            let Ok(spans) = parse_formatted_with_mentions(
                                &text,
                                slot.theme,
                                Some(&slot.current_nick),
                            ) else {
                                continue;
                            };
                            let sender_key = NickKey::normalize(&sender, mapping);
                            let view = build_message_view(
                                slot, channel_id, sender, sender_key, spans, kind, None, ts_ms,
                                None, None,
                            );
                            hydrated_buf.push_back(view);
                        }
                    }
                    for live in live_existing {
                        hydrated_buf.push_back(live);
                    }
                    let window = hydrated_buf.latest_window(limit);
                    messages = window.messages;
                    has_more_before = window.has_more_before;
                    slot.scrollbacks.insert(channel_id, hydrated_buf);
                }
            }
        }
    }

    // When the local buffer cannot satisfy the request (unknown anchor or the
    // oldest local message was already reached), ask the server for older
    // history if `chathistory` is negotiated.
    let needs_remote = anchor.is_some() && (!anchor_found || !has_more_before);
    let chathistory_enabled =
        slot.cap.is_enabled("chathistory") || slot.cap.is_enabled("draft/chathistory");
    if needs_remote && chathistory_enabled {
        if let Some((target, selector)) = history_remote_target(slot, channel_id) {
            let line = format!("CHATHISTORY BEFORE {target} {selector} {limit}");
            if try_enqueue_line(slot, events, &line, now) {
                slot.pending_history
                    .insert(channel_id, PendingHistoryRequest { limit });
                return;
            }
        }
    } else if anchor.is_none() && just_hydrated && chathistory_enabled {
        if let Some(target) = slot
            .network
            .channels
            .get(&channel_id)
            .map(|ch| ch.name.trim().to_owned())
            .filter(|t| !t.is_empty() && validate_wire_token(t).is_ok())
        {
            let line = format!("CHATHISTORY LATEST {target} * {limit}");
            if try_enqueue_line(slot, events, &line, now) {
                slot.pending_history
                    .insert(channel_id, PendingHistoryRequest { limit });
                if messages.is_empty() {
                    return;
                }
            }
        }
    }

    // Recompute per-theme nick colors, avatars, and role prefixes because the
    // scrollback stores rendered views from the theme active at receive time.
    for view in &mut messages {
        refresh_message_theme(slot, channel_id, view);
        if let Some((delivery, server_msgid)) = slot.delivery_updates.get(&(channel_id, view.id)) {
            view.delivery = Some(*delivery);
            if server_msgid.is_some() {
                view.server_msgid = server_msgid.clone();
            }
        }
    }
    events.push(
        Event::HistoryWindowLoaded {
            server_id: slot.id,
            channel_id,
            messages,
            has_more_before,
            read_marker,
        },
        now,
    );
}

/// Resolves a thread root by local [`MsgId`] and collects all flat descendants
/// (replies, replies to replies) from `ChannelState.replies` supplemented by
/// the scrollback's `reply_to` links so local optimistic replies are included.
fn handle_open_thread(
    slot: &mut ServerSlot,
    events: &mut EventCollector,
    request_id: u64,
    channel_id: ChannelId,
    msg_id: MsgId,
    now: Instant,
) {
    let mut root = slot
        .scrollbacks
        .get(&channel_id)
        .and_then(|buffer| buffer.get_by_id(msg_id))
        .cloned();
    if let Some(view) = root.as_mut() {
        // Local optimistic messages learn their server `msgid` asynchronously
        // via `echo-message`; use the stored delivery update when available.
        if view.server_msgid.is_none() {
            if let Some((_, Some(server_msgid))) = slot.delivery_updates.get(&(channel_id, view.id))
            {
                view.server_msgid = Some(server_msgid.clone());
            }
        }
        refresh_message_theme(slot, channel_id, view);
        apply_delivery_update(slot, channel_id, view);
    }

    let mut replies = Vec::new();
    if let Some(root_view) = root.as_ref() {
        let Some(buffer) = slot.scrollbacks.get(&channel_id) else {
            events.push(
                Event::ThreadLoaded {
                    request_id,
                    server_id: slot.id,
                    channel_id,
                    root,
                    replies,
                },
                now,
            );
            return;
        };

        let mut parent_msgids: std::collections::VecDeque<String> =
            std::collections::VecDeque::new();
        if let Some(root_sid) = root_view.server_msgid.as_ref() {
            parent_msgids.push_back(root_sid.clone());
        }

        let mut visited_msgids: HashSet<String> = HashSet::new();
        let mut seen_ids: HashSet<MsgId> = HashSet::new();
        seen_ids.insert(root_view.id);
        let mut collected: Vec<ChatMessageView> = Vec::new();

        let try_push_child = |child: &ChatMessageView,
                              collected: &mut Vec<ChatMessageView>,
                              seen_ids: &mut HashSet<MsgId>,
                              parent_msgids: &mut std::collections::VecDeque<String>,
                              visited_msgids: &mut HashSet<String>| {
            if !seen_ids.insert(child.id) {
                return;
            }
            let mut view = child.clone();
            refresh_message_theme(slot, channel_id, &mut view);
            apply_delivery_update(slot, channel_id, &mut view);
            if let Some(sid) = view.server_msgid.clone() {
                if visited_msgids.insert(sid.clone()) {
                    parent_msgids.push_back(sid);
                }
            }
            collected.push(view);
        };

        // 1) Primary index: ChannelState.replies (parent server_msgid -> child server_msgids).
        let channel_replies = slot
            .network
            .channels
            .get(&channel_id)
            .map(|channel| channel.replies.clone())
            .unwrap_or_default();
        while let Some(parent_sid) = parent_msgids.pop_front() {
            if let Some(children) = channel_replies.get(&parent_sid) {
                for child_sid in children {
                    if let Some(child) = buffer.find_by_server_msgid(child_sid) {
                        try_push_child(
                            child,
                            &mut collected,
                            &mut seen_ids,
                            &mut parent_msgids,
                            &mut visited_msgids,
                        );
                    }
                }
            }
        }

        // 2) Supplement with local scrollback `reply_to` links (covers own
        // optimistic replies and history batches that predate the index).
        let mut target_msgids: HashSet<String> = HashSet::new();
        if let Some(root_sid) = root_view.server_msgid.as_ref() {
            target_msgids.insert(root_sid.clone());
        }
        for view in &collected {
            if let Some(sid) = view.server_msgid.as_ref() {
                target_msgids.insert(sid.clone());
            }
        }
        loop {
            let before = collected.len();
            for candidate in buffer.iter() {
                let Some(parent) = candidate.reply_to.as_ref() else {
                    continue;
                };
                if !target_msgids.contains(parent) || seen_ids.contains(&candidate.id) {
                    continue;
                }
                let mut view = candidate.clone();
                refresh_message_theme(slot, channel_id, &mut view);
                apply_delivery_update(slot, channel_id, &mut view);
                seen_ids.insert(view.id);
                if let Some(sid) = view.server_msgid.clone() {
                    if visited_msgids.insert(sid.clone()) {
                        parent_msgids.push_back(sid.clone());
                    }
                    target_msgids.insert(sid);
                }
                collected.push(view);
            }
            // Follow deeper reply chains discovered in the scan.
            let mut progressed = collected.len() != before;
            while let Some(parent_sid) = parent_msgids.pop_front() {
                if let Some(children) = channel_replies.get(&parent_sid) {
                    for child_sid in children {
                        if let Some(child) = buffer.find_by_server_msgid(child_sid) {
                            let old = collected.len();
                            try_push_child(
                                child,
                                &mut collected,
                                &mut seen_ids,
                                &mut parent_msgids,
                                &mut visited_msgids,
                            );
                            if collected.len() != old {
                                progressed = true;
                            }
                        }
                    }
                }
            }
            if !progressed {
                break;
            }
        }

        collected.sort_by(|a, b| {
            a.timestamp_ms
                .cmp(&b.timestamp_ms)
                .then_with(|| a.id.0.cmp(&b.id.0))
        });
        if collected.len() > MAX_THREAD_REPLIES {
            let drop_count = collected.len() - MAX_THREAD_REPLIES;
            collected.drain(0..drop_count);
        }
        replies = collected;
    }

    events.push(
        Event::ThreadLoaded {
            request_id,
            server_id: slot.id,
            channel_id,
            root,
            replies,
        },
        now,
    );
}

fn apply_delivery_update(slot: &ServerSlot, channel_id: ChannelId, view: &mut ChatMessageView) {
    if let Some((delivery, server_msgid)) = slot.delivery_updates.get(&(channel_id, view.id)) {
        view.delivery = Some(*delivery);
        if server_msgid.is_some() {
            view.server_msgid = server_msgid.clone();
        }
    }
}

/// Builds `(target, selector)` for `CHATHISTORY BEFORE` using the oldest local
/// message reference (`msgid=` when known, otherwise an ISO-8601 UTC
/// `timestamp=` derived from `server-time`/local timestamp).
fn history_remote_target(slot: &ServerSlot, channel_id: ChannelId) -> Option<(String, String)> {
    let channel = slot.network.channels.get(&channel_id)?;
    let target = channel.name.trim();
    if target.is_empty() || validate_wire_token(target).is_err() {
        return None;
    }
    let buffer = slot.scrollbacks.get(&channel_id)?;
    let oldest = buffer.iter().next()?;
    let selector = if let Some(msgid) = oldest.server_msgid.as_deref() {
        let clean = msgid.trim();
        if !clean.is_empty() && validate_wire_token(clean).is_ok() {
            format!("msgid={clean}")
        } else {
            format!("timestamp={}", format_server_time_ms(oldest.timestamp_ms))
        }
    } else {
        format!("timestamp={}", format_server_time_ms(oldest.timestamp_ms))
    };
    Some((target.to_owned(), selector))
}

/// Parses a single line written by `LogWriter` (`YYYY-MM-DDTHH:MM:SSZ <nick> text`,
/// `* nick action`, or `-nick- notice`) back into `(timestamp_ms, sender, kind, text)`.
fn parse_log_line(line: &str) -> Option<(u64, String, MessageKind, String)> {
    let (ts_str, rest) = line.split_once(' ')?;
    let ts_ms = parse_rfc3339_utc_ms(ts_str).unwrap_or(0);
    if let Some(after_lt) = rest.strip_prefix('<') {
        let (nick, text) = after_lt.split_once("> ")?;
        return Some((ts_ms, nick.to_owned(), MessageKind::Chat, text.to_owned()));
    }
    if let Some(after_star) = rest.strip_prefix("* ") {
        let (nick, text) = after_star.split_once(' ')?;
        return Some((ts_ms, nick.to_owned(), MessageKind::Action, text.to_owned()));
    }
    if let Some(after_dash) = rest.strip_prefix('-') {
        let (nick, text) = after_dash.split_once("- ")?;
        return Some((ts_ms, nick.to_owned(), MessageKind::Notice, text.to_owned()));
    }
    None
}

/// Parses a minimal `YYYY-MM-DDTHH:MM:SSZ` timestamp into UTC milliseconds.
fn parse_rfc3339_utc_ms(s: &str) -> Option<u64> {
    let b = s.as_bytes();
    if b.len() < 20
        || b[4] != b'-'
        || b[7] != b'-'
        || b[10] != b'T'
        || b[13] != b':'
        || b[16] != b':'
    {
        return None;
    }
    let y: i64 = s.get(0..4)?.parse().ok()?;
    let m: u64 = s.get(5..7)?.parse().ok()?;
    let d: u64 = s.get(8..10)?.parse().ok()?;
    let hh: u64 = s.get(11..13)?.parse().ok()?;
    let mm: u64 = s.get(14..16)?.parse().ok()?;
    let ss: u64 = s.get(17..19)?.parse().ok()?;
    if !(1..=12).contains(&m) || !(1..=31).contains(&d) || hh > 23 || mm > 59 || ss > 60 {
        return None;
    }
    // Howard Hinnant's civil-from-days inverse (days since 1970-01-01).
    let y_adj = if m <= 2 { y - 1 } else { y };
    let era = y_adj.div_euclid(400);
    let yoe = y_adj.rem_euclid(400) as u64;
    let mp = if m > 2 { m - 3 } else { m + 9 };
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe as i64 - 719_468;
    if days < 0 {
        return None;
    }
    let secs = (days as u64) * 86_400 + hh * 3_600 + mm * 60 + ss;
    Some(secs.saturating_mul(1_000))
}

/// Formats UTC milliseconds as an RFC 3339 / IRCv3 `server-time` timestamp.
fn format_server_time_ms(ms: u64) -> String {
    let total_secs = ms / 1000;
    let millis = ms % 1000;
    let days = (total_secs / 86_400) as i64;
    let rem = total_secs % 86_400;
    let hour = rem / 3600;
    let minute = (rem % 3600) / 60;
    let second = rem % 60;
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if month <= 2 { y + 1 } else { y };
    format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}.{millis:03}Z")
}

fn search_hits_for_buffer(
    slot: &ServerSlot,
    channel_id: ChannelId,
    buffer: &ScrollbackBuffer,
    query: &str,
    limit: usize,
) -> Vec<SearchHit> {
    let channel_name = slot
        .network
        .channels
        .get(&channel_id)
        .map(|channel| channel.name.clone());
    search_scrollback(buffer, query, limit)
        .into_iter()
        .map(|mut hit| {
            hit.server_id = Some(slot.id);
            hit.channel_id = Some(channel_id);
            hit.channel_name = channel_name.clone();
            hit
        })
        .collect()
}

#[allow(clippy::too_many_arguments)]
fn handle_search_channel(
    slots: &[ServerSlot],
    events: &mut EventCollector,
    request_id: u64,
    server_id: ServerId,
    channel_id: ChannelId,
    scope: SearchScope,
    query: &str,
    limit: usize,
    now: Instant,
) {
    let limit = limit.min(MAX_SEARCH_LIMIT);
    let mut hits = Vec::new();
    let parsed = ParsedSearchQuery::parse(query);
    if !parsed.invalid_dates.is_empty() {
        events.push(
            Event::UserFriendlyNotice {
                server_id: Some(server_id),
                severity: NoticeSeverity::Warning,
                title: "Invalid search date".to_owned(),
                body: format!(
                    "Ignored invalid date filter(s): {}. Expected YYYY-MM-DD.",
                    parsed.invalid_dates.join(", ")
                ),
                action: None,
                notice_code: Some("search.invalid_date".to_owned()),
            },
            now,
        );
    }
    if limit > 0 && !query.trim().is_empty() {
        match scope {
            SearchScope::Channel => {
                if let Some(slot) = slots.iter().find(|slot| slot.id == server_id) {
                    if let Some(buffer) = slot.scrollbacks.get(&channel_id) {
                        hits = search_hits_for_buffer(slot, channel_id, buffer, query, limit);
                    }
                }
            }
            SearchScope::Server => {
                if let Some(slot) = slots.iter().find(|slot| slot.id == server_id) {
                    for (id, buffer) in &slot.scrollbacks {
                        if is_status_channel_id(*id) {
                            continue;
                        }
                        hits.extend(search_hits_for_buffer(slot, *id, buffer, query, limit));
                    }
                }
            }
            SearchScope::All => {
                for slot in slots {
                    for (id, buffer) in &slot.scrollbacks {
                        if is_status_channel_id(*id) {
                            continue;
                        }
                        hits.extend(search_hits_for_buffer(slot, *id, buffer, query, limit));
                    }
                }
            }
        }
        if scope != SearchScope::Channel && hits.len() > 1 {
            hits.sort_by(|a, b| {
                b.timestamp_ms
                    .cmp(&a.timestamp_ms)
                    .then_with(|| b.msg_id.0.cmp(&a.msg_id.0))
            });
            hits.truncate(limit);
        }
    }
    events.push(Event::SearchResults { request_id, hits }, now);
}

/// Upper bound enforced by the engine for a single quick-switcher response.
const MAX_QUICK_SWITCH_RESULTS: usize = 50;

fn handle_quick_switch(
    slots: &[ServerSlot],
    events: &mut EventCollector,
    query: &str,
    limit: usize,
    now: Instant,
) {
    let limit = limit.min(MAX_QUICK_SWITCH_RESULTS);
    let mut candidates = Vec::new();
    for slot in slots {
        let raw_name = slot.config.name.trim();
        let server_name = if raw_name.is_empty() {
            sanitize_remote_plain(&slot.config.host)
        } else {
            sanitize_remote_plain(raw_name)
        };
        let mut network_unread = 0u32;
        let mut network_mentions = 0u32;
        let mut network_last_activity = 0u64;
        for channel in slot.network.channels.values() {
            if is_status_channel_id(channel.id) {
                continue;
            }
            let last_activity_ms = slot
                .scrollbacks
                .get(&channel.id)
                .and_then(|buffer| buffer.iter_rev().next())
                .map(|message| message.timestamp_ms)
                .unwrap_or(0);
            if last_activity_ms > network_last_activity {
                network_last_activity = last_activity_ms;
            }
            network_unread = network_unread.saturating_add(channel.unread_count);
            network_mentions = network_mentions.saturating_add(channel.mention_count);
            let kind = if is_channel_name(slot, &channel.name) {
                QuickSwitchKind::Channel
            } else {
                QuickSwitchKind::DirectMessage
            };
            candidates.push(QuickSwitchCandidate {
                server_id: slot.id,
                channel_id: channel.id,
                kind,
                label: sanitize_remote_plain(&channel.name),
                server_name: server_name.clone(),
                unread_count: channel.unread_count,
                mention_count: channel.mention_count,
                last_activity_ms,
            });
        }
        candidates.push(QuickSwitchCandidate {
            server_id: slot.id,
            channel_id: ChannelId(0),
            kind: QuickSwitchKind::Network,
            label: server_name.clone(),
            server_name,
            unread_count: network_unread,
            mention_count: network_mentions,
            last_activity_ms: network_last_activity,
        });
    }
    let items = rank_quick_switch(query, &candidates, limit);
    events.push(Event::QuickSwitchResults { items }, now);
}

fn handle_mark_read(
    slot: &mut ServerSlot,
    events: &mut EventCollector,
    channel_id: ChannelId,
    up_to: MsgId,
    now: Instant,
) {
    if let Some(channel) = slot.network.channels.get_mut(&channel_id) {
        channel.mark_read(up_to);
    }
    emit_channel_list(slot, events, now);
}

fn handle_toggle_favorite(
    slot: &mut ServerSlot,
    events: &mut EventCollector,
    channel_id: ChannelId,
    favorite: Option<bool>,
    now: Instant,
) {
    if is_status_channel_id(channel_id) || !slot.network.channels.contains_key(&channel_id) {
        return;
    }
    let next = favorite.unwrap_or_else(|| !slot.favorites.contains(&channel_id));
    if next {
        slot.favorites.insert(channel_id);
    } else {
        slot.favorites.remove(&channel_id);
    }
    emit_channel_list(slot, events, now);
}

fn handle_toggle_mute(
    slot: &mut ServerSlot,
    events: &mut EventCollector,
    channel_id: ChannelId,
    muted: Option<bool>,
    now: Instant,
) {
    if is_status_channel_id(channel_id) || !slot.network.channels.contains_key(&channel_id) {
        return;
    }
    let next = muted.unwrap_or_else(|| !slot.muted.contains(&channel_id));
    if next {
        slot.muted.insert(channel_id);
    } else {
        slot.muted.remove(&channel_id);
    }
    events.push(
        Event::ChannelMuteChanged {
            server_id: slot.id,
            channel_id,
            muted: next,
        },
        now,
    );
    emit_channel_list(slot, events, now);
}

fn handle_set_active_channel(
    slot: &mut ServerSlot,
    events: &mut EventCollector,
    channel_id: ChannelId,
    now: Instant,
) {
    slot.active_channel = Some(channel_id);
    let latest = slot
        .scrollbacks
        .get(&channel_id)
        .and_then(|buffer| buffer.iter_rev().next())
        .map(|message| message.id);
    if let Some(channel) = slot.network.channels.get_mut(&channel_id) {
        channel.unread_count = 0;
        channel.mention_count = 0;
        if let Some(latest) = latest {
            channel.mark_read(latest);
        }
    }
    emit_channel_list(slot, events, now);
}

fn sanitize_line_fragment(input: &str) -> String {
    input
        .chars()
        .map(|ch| match ch {
            '\r' | '\n' | '\0' => ' ',
            _ => ch,
        })
        .collect()
}

fn request_znc_playback(slot: &mut ServerSlot, events: &mut EventCollector, now: Instant) {
    if slot.playback_requested || !slot.cap.is_enabled("znc.in/playback") {
        return;
    }

    // ZNC's playback selector is exclusive, so overlap by one millisecond to
    // include messages sharing the latest server-time timestamp.
    let from_ms = slot.playback_cursor_ms.saturating_sub(1);
    let from_seconds = from_ms / 1_000;
    let from_millis = from_ms % 1_000;
    let line = format!("PRIVMSG *playback :PLAY * {from_seconds}.{from_millis:03}");
    match slot.limiter.enqueue(Priority::Interactive, line) {
        Ok(()) => slot.playback_requested = true,
        Err(QueueFull) => push_outbound_queue_full(slot, events, now),
    }
}

fn send_post_registration_commands(
    slot: &mut ServerSlot,
    events: &mut EventCollector,
    now: Instant,
) {
    request_znc_playback(slot, events, now);
    let auto_join = slot.config.auto_join.clone();
    for entry in auto_join {
        let trimmed = entry.trim();
        if trimmed.is_empty() {
            continue;
        }
        let (channel, key) = split_auto_join_entry(trimmed);
        let channel = sanitize_line_fragment(channel);
        if channel.is_empty() {
            continue;
        }
        let line = match key {
            Some(key) if !key.is_empty() => {
                format!("JOIN {channel} {}", sanitize_line_fragment(key))
            }
            _ => format!("JOIN {channel}"),
        };
        enqueue_line(slot, events, &line, now);
    }
    let perform = slot.config.perform.clone();
    for raw in perform {
        let trimmed = raw.trim();
        let command = trimmed.strip_prefix('/').unwrap_or(trimmed);
        if command.is_empty() {
            continue;
        }
        enqueue_line(slot, events, &sanitize_line_fragment(command), now);
    }
}

fn next_alt_nick(slot: &mut ServerSlot) -> Option<String> {
    while slot.alt_nick_index < slot.config.alt_nicks.len() {
        let candidate = slot.config.alt_nicks[slot.alt_nick_index].trim().to_owned();
        slot.alt_nick_index += 1;
        if candidate.is_empty()
            || candidate.eq_ignore_ascii_case(&slot.current_nick)
            || candidate.chars().any(char::is_whitespace)
        {
            continue;
        }
        return Some(candidate);
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::VecDeque;

    use irc_core::{AppearancePatch, CapTogglePatch, GeneralPatch, MessagesPatch, PrivacyPatch};
    use irc_testkit::{FaultScenario, MockConfig, MockIrcServer};

    #[derive(Default)]
    struct MemorySink {
        saved: Mutex<Vec<ConfigPatch>>,
        fail: bool,
    }

    impl ConfigSink for MemorySink {
        fn save(&self, patch: &ConfigPatch) -> Result<(), String> {
            if self.fail {
                return Err("disk full".to_owned());
            }
            self.saved
                .lock()
                .map_err(|_| "sink lock poisoned".to_owned())?
                .push(patch.clone());
            Ok(())
        }
    }

    fn test_server(id: u32, port: u16) -> EngineServerConfig {
        EngineServerConfig::new(
            ServerId(id),
            "127.0.0.1",
            port,
            TlsMode::PlainLoopback,
            "alice",
        )
    }

    fn next_event(
        engine: &Engine,
        pending: &mut VecDeque<Event>,
        timeout: Duration,
    ) -> Option<Event> {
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

    #[test]
    fn remote_field_sanitization_strips_ansi_bidi_and_mirc_codes() {
        assert_eq!(
            sanitize_remote_plain("\x1B[31m\x02Alice\u{202E}\x1B]0;x\x07"),
            "Alice"
        );
        assert_eq!(prefix_nick(Some("Bad\x1B[31mNick!u@h")), "BadNick");
        assert_eq!(
            sanitize_remote_text("Topic \x1B[2J\x0304red\x0F 👨‍👩‍👧‍👦"),
            "Topic \x0304red\x0F 👨‍👩‍👧‍👦"
        );
        assert_eq!(sanitize_remote_plain("👨‍👩‍👧‍👦 ❤️"), "👨‍👩‍👧‍👦 ❤️");
    }

    #[test]
    fn runtime_options_normalize_ignored_and_match_highlights() {
        let options = RuntimeOptions {
            ignored: normalize_ignored(&[" Alice ".to_owned(), "bot*".to_owned(), String::new()]),
            highlights: vec!["Zirc".to_owned(), "release".to_owned()],
            ..RuntimeOptions::default()
        };
        assert!(options.is_ignored("alice"));
        assert!(options.is_ignored("ALICE"));
        assert!(options.is_ignored("Bot123"));
        assert!(!options.is_ignored("bob"));
        assert!(options.is_highlighted("New ZIRC build"));
        assert!(options.is_highlighted("release notes"));
        assert!(!options.is_highlighted("hello"));
    }

    #[test]
    fn update_config_validates_sink_and_cap_toggles_e2e() {
        let server = MockIrcServer::spawn_with(MockConfig {
            caps: "sasl message-tags server-time batch echo-message labeled-response \
                   away-notify typing draft/reply draft/react chathistory"
                .to_owned(),
            scenario: FaultScenario::BurstOnJoin {
                count: 1,
                batched: false,
            },
            ..MockConfig::default()
        })
        .expect("spawn mock server");
        let sink = Arc::new(MemorySink::default());
        let engine = Engine::spawn_with_sink(
            EngineConfig::default(),
            vec![test_server(1, server.addr().port())],
            Arc::clone(&sink) as Arc<dyn ConfigSink>,
        )
        .expect("engine should spawn");
        let mut pending = VecDeque::new();

        let patch = ConfigPatch {
            general: Some(GeneralPatch {
                language: Some("en".to_owned()),
                ..GeneralPatch::default()
            }),
            appearance: Some(AppearancePatch {
                font_scale: Some(1.25),
                ..AppearancePatch::default()
            }),
            messages: Some(MessagesPatch {
                caps: Some(CapTogglePatch {
                    echo_message: Some(false),
                    away_notify: Some(false),
                    ..CapTogglePatch::default()
                }),
                ignored: Some(vec!["Bot".to_owned()]),
                highlights: Some(vec!["burst".to_owned()]),
                ..MessagesPatch::default()
            }),
            privacy: Some(PrivacyPatch {
                send_typing: Some(false),
                ..PrivacyPatch::default()
            }),
            ..ConfigPatch::default()
        };
        engine
            .try_send(Command::UpdateConfig {
                patch: Box::new(patch.clone()),
            })
            .expect("enqueue UpdateConfig");

        wait_for(&engine, &mut pending, Duration::from_secs(3), |event| {
            matches!(event, Event::ConfigUpdated { revision: 1 })
        })
        .expect("valid patch should emit ConfigUpdated{revision:1}");
        {
            let saved = sink.saved.lock().expect("sink lock");
            assert_eq!(saved.len(), 1);
            assert_eq!(saved[0], patch);
        }

        // Invalid enum/range is rejected with a notice and never reaches the sink.
        engine
            .try_send(Command::UpdateConfig {
                patch: Box::new(ConfigPatch {
                    appearance: Some(AppearancePatch {
                        font_scale: Some(9.0),
                        ..AppearancePatch::default()
                    }),
                    ..ConfigPatch::default()
                }),
            })
            .expect("enqueue invalid UpdateConfig");
        wait_for(&engine, &mut pending, Duration::from_secs(3), |event| {
            matches!(
                event,
                Event::UserFriendlyNotice {
                    severity: NoticeSeverity::Warning,
                    title,
                    ..
                } if title == "Invalid settings"
            )
        })
        .expect("invalid patch should emit warning notice");
        assert_eq!(sink.saved.lock().expect("sink lock").len(), 1);

        // Connect and verify CAP negotiation honors the toggled-off capabilities.
        engine
            .try_send(Command::ConnectServer {
                server_id: ServerId(1),
            })
            .expect("enqueue ConnectServer");
        wait_for(&engine, &mut pending, Duration::from_secs(5), |event| {
            matches!(
                event,
                Event::ServerStateChanged {
                    server_id: ServerId(1),
                    state: ConnectionState::Registered { .. },
                }
            )
        })
        .expect("engine should register");
        let recorded = server.recorded_commands();
        let requested: String = recorded
            .iter()
            .filter(|line| line.starts_with("CAP REQ :"))
            .cloned()
            .collect::<Vec<_>>()
            .join(" ");
        assert!(requested.contains("typing"), "{requested:?}");
        assert!(requested.contains("message-tags"), "{requested:?}");
        assert!(requested.contains("draft/reply"), "{requested:?}");
        assert!(!requested.contains("echo-message"), "{requested:?}");
        assert!(!requested.contains("away-notify"), "{requested:?}");

        // Ignored nick (case-folded) suppresses the burst message from `bot`.
        engine
            .try_send(Command::JoinChannel {
                server_id: ServerId(1),
                name: "#test".to_owned(),
                key: None,
            })
            .expect("enqueue JoinChannel");
        wait_for(&engine, &mut pending, Duration::from_secs(3), |event| {
            matches!(
                event,
                Event::ChannelListUpdated {
                    server_id: ServerId(1),
                    ..
                }
            )
        })
        .expect("join should update channel list");
        let ignored_message =
            wait_for(&engine, &mut pending, Duration::from_millis(300), |event| {
                matches!(
                    event,
                    Event::MessagesAppended { messages, .. }
                        if messages.iter().any(|m| m.sender.eq_ignore_ascii_case("bot"))
                )
            });
        assert!(
            ignored_message.is_none(),
            "ignored sender message must be filtered"
        );

        engine.shutdown();
        server.shutdown();
    }

    #[test]
    fn update_config_sink_failure_emits_error_notice_without_applying() {
        let sink = Arc::new(MemorySink {
            saved: Mutex::new(Vec::new()),
            fail: true,
        });
        let engine = Engine::spawn_with_sink(
            EngineConfig::default(),
            Vec::new(),
            Arc::clone(&sink) as Arc<dyn ConfigSink>,
        )
        .expect("engine should spawn");
        let mut pending = VecDeque::new();

        engine
            .try_send(Command::UpdateConfig {
                patch: Box::new(ConfigPatch {
                    general: Some(GeneralPatch {
                        language: Some("en".to_owned()),
                        ..GeneralPatch::default()
                    }),
                    ..ConfigPatch::default()
                }),
            })
            .expect("enqueue UpdateConfig");
        wait_for(&engine, &mut pending, Duration::from_secs(3), |event| {
            matches!(
                event,
                Event::UserFriendlyNotice {
                    severity: NoticeSeverity::Error,
                    title,
                    body,
                    ..
                } if title == "Could not save settings" && body.contains("disk full")
            )
        })
        .expect("sink error should surface as an error notice");
        assert!(
            wait_for(&engine, &mut pending, Duration::from_millis(100), |event| {
                matches!(event, Event::ConfigUpdated { .. })
            })
            .is_none(),
            "failed save must not emit ConfigUpdated"
        );
        assert!(sink.saved.lock().expect("sink lock").is_empty());
        engine.shutdown();
    }

    #[test]
    fn toggle_favorite_and_mute_update_channel_state() {
        let server = MockIrcServer::spawn().expect("spawn mock server");
        let engine = Engine::spawn(
            EngineConfig::default(),
            vec![test_server(2, server.addr().port())],
        )
        .expect("engine should spawn");
        let mut pending = VecDeque::new();

        engine
            .try_send(Command::ConnectServer {
                server_id: ServerId(2),
            })
            .expect("enqueue ConnectServer");
        wait_for(&engine, &mut pending, Duration::from_secs(5), |event| {
            matches!(
                event,
                Event::ServerStateChanged {
                    server_id: ServerId(2),
                    state: ConnectionState::Registered { .. },
                }
            )
        })
        .expect("engine should register");

        engine
            .try_send(Command::JoinChannel {
                server_id: ServerId(2),
                name: "#fans".to_owned(),
                key: None,
            })
            .expect("enqueue JoinChannel");
        let channel_id = wait_for(&engine, &mut pending, Duration::from_secs(5), |event| {
            matches!(
                event,
                Event::ChannelListUpdated { server_id: ServerId(2), channels }
                    if channels.iter().any(|c| c.name == "#fans")
            )
        })
        .and_then(|event| match event {
            Event::ChannelListUpdated { channels, .. } => channels
                .into_iter()
                .find(|c| c.name == "#fans")
                .map(|c| c.id),
            _ => None,
        })
        .expect("joined channel should appear in ChannelListUpdated");

        engine
            .try_send(Command::ToggleFavorite {
                server_id: ServerId(2),
                channel_id,
                favorite: Some(true),
            })
            .expect("enqueue ToggleFavorite");
        let favorite_on = wait_for(&engine, &mut pending, Duration::from_secs(5), |event| {
            matches!(
                event,
                Event::ChannelListUpdated { server_id: ServerId(2), channels }
                    if channels.iter().any(|c| c.id == channel_id && c.is_favorite)
            )
        });
        assert!(favorite_on.is_some(), "favorite should be reflected");

        engine
            .try_send(Command::ToggleFavorite {
                server_id: ServerId(2),
                channel_id,
                favorite: None,
            })
            .expect("enqueue ToggleFavorite toggle");
        let favorite_off = wait_for(&engine, &mut pending, Duration::from_secs(5), |event| {
            matches!(
                event,
                Event::ChannelListUpdated { server_id: ServerId(2), channels }
                    if channels.iter().any(|c| c.id == channel_id && !c.is_favorite)
            )
        });
        assert!(favorite_off.is_some(), "favorite toggle should unpin");

        engine
            .try_send(Command::ToggleMute {
                server_id: ServerId(2),
                channel_id,
                muted: Some(true),
            })
            .expect("enqueue ToggleMute");
        let muted = wait_for(&engine, &mut pending, Duration::from_secs(5), |event| {
            matches!(
                event,
                Event::ChannelMuteChanged { server_id: ServerId(2), channel_id: id, muted: true }
                    if *id == channel_id
            )
        });
        assert!(muted.is_some(), "mute change should be emitted");
        let listed = wait_for(&engine, &mut pending, Duration::from_secs(5), |event| {
            matches!(
                event,
                Event::ChannelListUpdated {
                    server_id: ServerId(2),
                    ..
                }
            )
        });
        assert!(listed.is_some(), "mute toggle should refresh channel list");

        // Status buffer cannot be pinned or muted.
        let status_id = ChannelId(STATUS_CHANNEL_ID_BASE + 2);
        engine
            .try_send(Command::ToggleFavorite {
                server_id: ServerId(2),
                channel_id: status_id,
                favorite: Some(true),
            })
            .expect("enqueue status ToggleFavorite");
        let ignored = wait_for(&engine, &mut pending, Duration::from_millis(150), |event| {
            matches!(
                event,
                Event::ChannelListUpdated { channels, .. }
                    if channels.iter().any(|c| c.id == status_id && c.is_favorite)
            )
        });
        assert!(ignored.is_none(), "status buffer cannot be pinned");

        engine.shutdown();
        server.shutdown();
    }

    #[test]
    fn update_config_without_sink_applies_and_increments_revision() {
        let engine =
            Engine::spawn(EngineConfig::default(), Vec::new()).expect("engine should spawn");
        let mut pending = VecDeque::new();

        for expected in 1..=2u64 {
            engine
                .try_send(Command::UpdateConfig {
                    patch: Box::new(ConfigPatch {
                        messages: Some(MessagesPatch {
                            caps: Some(CapTogglePatch {
                                typing: Some(expected == 1),
                                ..CapTogglePatch::default()
                            }),
                            ..MessagesPatch::default()
                        }),
                        ..ConfigPatch::default()
                    }),
                })
                .expect("enqueue UpdateConfig");
            wait_for(
                &engine,
                &mut pending,
                Duration::from_secs(3),
                |event| matches!(event, Event::ConfigUpdated { revision } if *revision == expected),
            )
            .expect("patch should emit incremented revision");
        }
        engine.shutdown();
    }

    #[test]
    fn channel_list_timeout_emits_unavailable_notice() {
        let config = EngineConfig::default();
        let mut slot = ServerSlot::new(test_server(98, 1), &config, None, None);
        let now = Instant::now();
        slot.pending_list = Some(PendingChannelList {
            dirty: Vec::new(),
            truncated: false,
            started_at: now,
            last_entry_at: now,
            last_flush_at: now,
            is_background: false,
        });
        let (tx, rx) = mpsc::sync_channel(8);
        let mut events = EventCollector::new(tx, &config);

        expire_channel_list(
            &mut slot,
            &mut events,
            now + LIST_TIMEOUT - Duration::from_millis(1),
        );
        assert!(slot.pending_list.is_some());
        events.flush();
        assert!(rx.try_recv().is_err(), "not yet expired must not emit");

        expire_channel_list(&mut slot, &mut events, now + LIST_TIMEOUT);
        assert!(slot.pending_list.is_none());
        events.flush();
        let batch = rx.try_recv().expect("timeout events should be emitted");
        assert!(batch.events.iter().any(|event| matches!(
            event,
            Event::UserFriendlyNotice {
                server_id: Some(ServerId(98)),
                severity: NoticeSeverity::Warning,
                title,
                ..
            } if title == "Channel list unavailable"
        )));
    }

    #[test]
    fn pending_delivery_timeout_marks_failed_and_emits_notice() {
        let config = EngineConfig::default();
        let mut slot = ServerSlot::new(test_server(99, 1), &config, None, None);
        let channel_id = ChannelId(7);
        let now = Instant::now();
        slot.pending_deliveries.push(PendingDelivery {
            channel_id,
            target: "#slow".to_owned(),
            wire_text: "hello".to_owned(),
            msg_id: MsgId(3),
            sent_at: now,
        });
        let (tx, rx) = mpsc::sync_channel(8);
        let mut events = EventCollector::new(tx, &config);

        expire_pending_deliveries(
            &mut slot,
            &mut events,
            now + PENDING_DELIVERY_TIMEOUT - Duration::from_millis(1),
        );
        assert_eq!(slot.pending_deliveries.len(), 1);
        events.flush();
        assert!(rx.try_recv().is_err(), "not yet expired must not emit");

        let expired_at = now + PENDING_DELIVERY_TIMEOUT;
        expire_pending_deliveries(&mut slot, &mut events, expired_at);
        assert!(slot.pending_deliveries.is_empty());
        events.flush();
        let batch = rx.try_recv().expect("timeout events should be emitted");
        assert!(batch.events.iter().any(|event| matches!(
            event,
            Event::MessageDeliveryUpdated {
                server_id: ServerId(99),
                channel_id: id,
                msg_id: MsgId(3),
                server_msgid: None,
                delivery: DeliveryState::Failed,
            } if *id == channel_id
        )));
        assert!(batch.events.iter().any(|event| matches!(
            event,
            Event::UserFriendlyNotice {
                severity: NoticeSeverity::Error,
                title,
                ..
            } if title == "Message delivery timed out"
        )));
    }

    #[test]
    fn settings_patch_and_clear_history_emit_expected_events() {
        let engine = Engine::spawn(EngineConfig::default(), Vec::new()).expect("engine spawns");
        let mut pending = VecDeque::new();
        let patch = ConfigPatch {
            privacy: Some(PrivacyPatch {
                use_keyring: Some(false),
                ..PrivacyPatch::default()
            }),
            ..ConfigPatch::default()
        };
        engine
            .try_send(Command::UpdateConfig {
                patch: Box::new(patch),
            })
            .expect("enqueue UpdateConfig");
        let updated = wait_for(&engine, &mut pending, Duration::from_secs(2), |event| {
            matches!(event, Event::ConfigUpdated { revision: 1 })
        });
        assert!(
            updated.is_some(),
            "valid settings patch should emit ConfigUpdated"
        );

        engine
            .try_send(Command::ClearHistory)
            .expect("enqueue ClearHistory");
        let notice = wait_for(&engine, &mut pending, Duration::from_secs(2), |event| {
            matches!(
                event,
                Event::UserFriendlyNotice {
                    notice_code: Some(code),
                    ..
                } if code == "history_cleared"
            )
        });
        assert!(notice.is_some(), "ClearHistory should emit a notice");
    }
}
