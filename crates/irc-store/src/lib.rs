//! Zero-dependency persistence layer: XDG/OS paths, custom config parser/writer,
//! atomic file replacement, and background log rotation.

#![forbid(unsafe_code)]

pub mod atomic;
pub mod config;
pub mod emoji_pack;
pub mod keyring;
pub mod logger;
pub mod paths;
pub mod ui_state;

use std::collections::BTreeMap;
use std::fmt;
use std::path::PathBuf;

pub use atomic::write_atomic;
pub use config::{
    ConfigWarning, ParsedConfig, load_config, load_config_with_backend, migrate_config,
    parse_config, save_config, save_config_with_backend, serialize_config,
};
pub use emoji_pack::{
    EmojiPack, EmojiPackEmote, EmojiPackError, MAX_EMOTE_BYTES, MAX_EMOTES_PER_PACK,
    MAX_PACK_BYTES, MAX_PACK_MANIFEST_BYTES, MAX_PACKS, emoji_packs_dir, load_emoji_packs,
};
pub use keyring::{
    ArgvSecretTool, KEYRING_SERVICE, KeyringBackend, KeyringError, clear_args, clear_secret,
    keyring_available, lookup_args, lookup_secret, sasl_account, server_password_account,
    store_args, store_secret,
};
pub use ui_state::{
    DEFAULT_WINDOW_HEIGHT, DEFAULT_WINDOW_WIDTH, MAX_COLLAPSED_SECTIONS, MAX_DRAFT_BYTES,
    MAX_DRAFTS, MAX_DRAFTS_TOTAL_BYTES, MAX_RAIL_ORDER, MAX_UI_STATE_FILE_BYTES,
    MAX_WINDOW_DIMENSION, MAX_WINDOW_POSITION, MIN_WINDOW_HEIGHT, MIN_WINDOW_WIDTH,
    UI_STATE_SCHEMA_VERSION, UiState, UiStateLoad, WindowGeometry, draft_is_sensitive,
    is_valid_conversation_key, load_ui_state, normalize_ui_state, parse_ui_state, sanitize_draft,
    save_ui_state, serialize_ui_state,
};

/// Current configuration schema version written by [`serialize_config`].
pub const CONFIG_SCHEMA_VERSION: u32 = 2;
pub use logger::{
    DEFAULT_MAX_LOG_BYTES, LogWriter, UtcDate, civil_from_days, format_rfc3339_utc,
    format_utc_date, prune_logs, sanitize_path_component,
};

/// Wrapper for sensitive values (SASL passwords, channel keys) that never leaks in `Debug`.
#[derive(Clone, PartialEq, Eq)]
pub struct SecretString(String);

impl SecretString {
    /// Creates a new secret wrapper.
    #[must_use]
    pub fn new(secret: impl Into<String>) -> Self {
        Self(secret.into())
    }

    /// Exposes the underlying secret strictly at the point of authentication.
    #[must_use]
    pub fn expose(&self) -> &str {
        &self.0
    }

    /// Returns true if the stored secret is empty.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

impl fmt::Debug for SecretString {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("[REDACTED]")
    }
}

/// Platform-resolved application directories (XDG on Linux, AppData on Windows, Library on macOS).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StorePaths {
    /// Configuration directory (e.g. `~/.config/zirc`).
    pub config_dir: PathBuf,
    /// Persistent data and logs directory (e.g. `~/.local/share/zirc`).
    pub data_dir: PathBuf,
    /// Cache directory (e.g. `~/.cache/zirc`).
    pub cache_dir: PathBuf,
    /// State directory (e.g. `~/.local/state/zirc`).
    pub state_dir: PathBuf,
}

/// Policy for server event messages (`join`/`part`/`quit`/`nick`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SystemEventsMode {
    /// Show every server event.
    All,
    /// Collapse noisy join/part events (default).
    #[default]
    Smart,
    /// Hide all server events.
    Hidden,
}

impl SystemEventsMode {
    /// Canonical lowercase string used in the config file and JSON contract.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::All => "all",
            Self::Smart => "smart",
            Self::Hidden => "hidden",
        }
    }

    /// Parses the canonical string form.
    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "all" => Some(Self::All),
            "smart" => Some(Self::Smart),
            "hidden" => Some(Self::Hidden),
            _ => None,
        }
    }
}

/// Proxy protocol kind.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ProxyKind {
    /// SOCKS5 proxy (default).
    #[default]
    Socks5,
    /// HTTP CONNECT proxy.
    Http,
}

impl ProxyKind {
    /// Canonical lowercase string used in the config file and JSON contract.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Socks5 => "socks5",
            Self::Http => "http",
        }
    }

    /// Parses the canonical string form.
    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "socks5" => Some(Self::Socks5),
            "http" => Some(Self::Http),
            _ => None,
        }
    }
}

/// Proxy endpoint configuration (used globally under `[privacy]` and per server).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProxyConfig {
    /// Proxy protocol kind.
    pub kind: ProxyKind,
    /// Proxy hostname or IP literal.
    pub host: String,
    /// Proxy TCP port (`1..=65535`).
    pub port: u16,
}

impl Default for ProxyConfig {
    fn default() -> Self {
        Self {
            kind: ProxyKind::Socks5,
            host: String::new(),
            port: 1080,
        }
    }
}

/// Per-capability IRCv3 negotiation toggles.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CapToggles {
    /// Request `echo-message`.
    pub echo_message: bool,
    /// Request `message-tags`.
    pub message_tags: bool,
    /// Request `chathistory`.
    pub chathistory: bool,
    /// Request `typing`.
    pub typing: bool,
    /// Request `draft/reply`.
    pub draft_reply: bool,
    /// Request `draft/react`.
    pub draft_react: bool,
    /// Request `labeled-response`.
    pub labeled_response: bool,
    /// Request `away-notify`.
    pub away_notify: bool,
}

impl Default for CapToggles {
    fn default() -> Self {
        Self {
            echo_message: true,
            message_tags: true,
            chathistory: true,
            typing: true,
            draft_reply: true,
            draft_react: true,
            labeled_response: true,
            away_notify: true,
        }
    }
}

/// `[general]` top-level behaviour options.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GeneralConfig {
    /// UI language code (`pl` or `en`).
    pub language: String,
    /// Hide the window to tray instead of quitting on close.
    pub close_to_tray: bool,
    /// Register application for OS autostart.
    pub autostart: bool,
    /// Ask for confirmation before closing active connections.
    pub confirm_close: bool,
    /// External link handling (`browser`, `in-app`, `copy`).
    pub link_behavior: String,
}

impl Default for GeneralConfig {
    fn default() -> Self {
        Self {
            language: "pl".to_owned(),
            close_to_tray: false,
            autostart: false,
            confirm_close: true,
            link_behavior: "browser".to_owned(),
        }
    }
}

/// `[appearance]` visual and layout options.
#[derive(Debug, Clone, PartialEq)]
pub struct AppearanceConfig {
    /// Visual theme identifier (`dark`, `light`, `slate`, `high-contrast`, `system`).
    pub theme: String,
    /// Message row density (`cozy`, `compact`, `classic`).
    pub density: String,
    /// Global UI scale multiplier (`0.75..=2.0`).
    pub font_scale: f32,
    /// Base UI font size in pixels.
    pub ui_font_size: u32,
    /// Chat message font size in pixels.
    pub chat_font_size: u32,
    /// Timestamp format (`24h`, `12h`).
    pub time_format: String,
    /// Color nicknames using the WCAG-checked palette.
    pub nick_colors: bool,
    /// Render offline SVG avatars.
    pub avatars: bool,
    /// Panel visibility preference (`both`, `sidebar`, `chat`).
    pub panel_visibility: String,
    /// Render 1–3 emoji as jumbo glyphs.
    pub jumbo_emoji: bool,
    /// System/native emoji font style.
    pub emoji_style: String,
    /// Skin-tone preference (`none`, `light`, `medium-light`, `medium`, `medium-dark`, `dark`).
    pub skin_tone: String,
}

impl Default for AppearanceConfig {
    fn default() -> Self {
        Self {
            theme: "dark".to_owned(),
            density: "cozy".to_owned(),
            font_scale: 1.0,
            ui_font_size: 14,
            chat_font_size: 14,
            time_format: "24h".to_owned(),
            nick_colors: true,
            avatars: true,
            panel_visibility: "both".to_owned(),
            jumbo_emoji: true,
            emoji_style: "system".to_owned(),
            skin_tone: "none".to_owned(),
        }
    }
}

/// `[messages]` chat rendering, filtering, and CAP options.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MessagesConfig {
    /// Highlight keywords that trigger mention notifications.
    pub highlights: Vec<String>,
    /// Server event display mode.
    pub system_events: SystemEventsMode,
    /// Enter-key send mode (`enter-to-send` or `ctrl-enter-to-send`).
    pub enter_mode: String,
    /// Long message handling mode (`auto-split` or `block`).
    pub long_message_mode: String,
    /// Render mIRC formatting codes.
    pub mirc_colors: bool,
    /// Convert configured ASCII/text emoticons at presentation time.
    pub auto_ascii_emotes: bool,
    /// Allow entries marked nsfw in pickers and chat presentation.
    pub show_nsfw_emotes: bool,
    /// Ignored nickname patterns (matched case-insensitively).
    pub ignored: Vec<String>,
    /// Default `/part` reason.
    pub default_part: String,
    /// Default `/quit` reason.
    pub default_quit: String,
    /// IRCv3 CAP negotiation toggles.
    pub caps: CapToggles,
}

impl Default for MessagesConfig {
    fn default() -> Self {
        Self {
            highlights: Vec::new(),
            system_events: SystemEventsMode::Smart,
            enter_mode: "enter-to-send".to_owned(),
            long_message_mode: "auto-split".to_owned(),
            mirc_colors: true,
            auto_ascii_emotes: true,
            show_nsfw_emotes: false,
            ignored: Vec::new(),
            default_part: String::new(),
            default_quit: String::new(),
            caps: CapToggles::default(),
        }
    }
}

/// `[notifications]` desktop notification and badge options.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NotificationsConfig {
    /// Master notification toggle.
    pub enabled: bool,
    /// Notify only on nick/highlight mentions.
    pub mentions_only: bool,
    /// Notify on direct messages.
    pub dm: bool,
    /// Play notification sounds.
    pub sounds: bool,
    /// Do-not-disturb mode.
    pub dnd: bool,
    /// Show unread badge counters.
    pub badge: bool,
    /// Suppress notifications while the window is focused.
    pub active_window_suppress: bool,
}

impl Default for NotificationsConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            mentions_only: true,
            dm: true,
            sounds: true,
            dnd: false,
            badge: true,
            active_window_suppress: true,
        }
    }
}

/// `[shortcuts]` keyboard shortcut overrides (`action id -> key binding`).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ShortcutsConfig {
    /// Map of action identifier to key combination string.
    pub overrides: BTreeMap<String, String>,
}

/// Per-network history override (`[history.network.<id>]`).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct HistoryOverride {
    /// Override global logging enablement.
    pub logging: Option<bool>,
    /// Override global retention in days.
    pub retention_days: Option<u32>,
}

/// `[history]` chat logging and retention options.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HistoryConfig {
    /// Enable chat logging to disk.
    pub logging: bool,
    /// Retention window in days.
    pub retention_days: u32,
    /// Per-network overrides keyed by server id.
    pub per_network: BTreeMap<String, HistoryOverride>,
    /// Default export format (`txt`, `json`, `markdown`).
    pub export_format: String,
    /// Maximum number of recent log lines loaded into a channel on open.
    pub history_lines: usize,
}

impl Default for HistoryConfig {
    fn default() -> Self {
        Self {
            logging: true,
            retention_days: 30,
            per_network: BTreeMap::new(),
            export_format: "txt".to_owned(),
            history_lines: 5000,
        }
    }
}

/// Where a server's secrets (`sasl_password`, `server_password`) are persisted.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SecretStore {
    /// Secrets are stored in the `0600` configuration file (default / fallback).
    #[default]
    File,
    /// Secrets are stored in the system keyring via `secret-tool`.
    Keyring,
}

impl SecretStore {
    /// Canonical lowercase string used in the config file.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::File => "file",
            Self::Keyring => "keyring",
        }
    }

    /// Parses the canonical string form.
    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "file" => Some(Self::File),
            "keyring" => Some(Self::Keyring),
            _ => None,
        }
    }
}

/// `[privacy]` privacy, proxy, and typing options.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PrivacyConfig {
    /// Global proxy endpoint (when enabled).
    pub proxy: Option<ProxyConfig>,
    /// TLS verification policy (`verify`, `accept-self-signed`).
    pub tls_policy: String,
    /// Link preview fetching (always off by default; CSP blocks WebView fetch).
    pub previews: bool,
    /// Send `+typing` notifications.
    pub send_typing: bool,
    /// Sanitize control characters and ANSI escapes in rendered messages.
    pub sanitize: bool,
    /// Prefer the system keyring for server secrets (falls back to `0600` file).
    pub use_keyring: bool,
}

impl Default for PrivacyConfig {
    fn default() -> Self {
        Self {
            proxy: None,
            tls_policy: "verify".to_owned(),
            previews: false,
            send_typing: true,
            sanitize: true,
            use_keyring: true,
        }
    }
}

/// `[advanced]` diagnostics and raw logging options.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AdvancedConfig {
    /// Enable raw protocol logging.
    pub raw_log: bool,
    /// Diagnostic log verbosity (`error`, `warn`, `info`, `debug`).
    pub log_level: String,
}

impl Default for AdvancedConfig {
    fn default() -> Self {
        Self {
            raw_log: false,
            log_level: "info".to_owned(),
        }
    }
}

/// Configuration for a single IRC network profile.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServerConfig {
    /// Stable profile identifier.
    pub id: String,
    /// Human-friendly display name (e.g. "Libera.Chat").
    pub name: String,
    /// Server hostname.
    pub host: String,
    /// TCP port (default: 6697 for TLS).
    pub port: u16,
    /// Enables TLS with OS certificate verification (default: true).
    pub tls: bool,
    /// Preferred nickname.
    pub nick: String,
    /// Alternate nicknames tried after `433 ERR_NICKNAMEINUSE`.
    pub alt_nicks: Vec<String>,
    /// Optional `USER` username (falls back to `nick`).
    pub username: Option<String>,
    /// Optional `USER` real name (falls back to `nick`).
    pub realname: Option<String>,
    /// Optional SASL account username.
    pub sasl_username: Option<String>,
    /// Optional SASL password (redacted in Debug).
    pub sasl_password: Option<SecretString>,
    /// Optional SASL mechanism (`PLAIN`, `EXTERNAL`).
    pub sasl_mechanism: Option<String>,
    /// Optional server connection password (`PASS`, redacted in Debug).
    pub server_password: Option<SecretString>,
    /// Where this server's secrets are persisted (`file` or `keyring`).
    pub secret_store: SecretStore,
    /// Connect automatically on startup.
    pub autoconnect: bool,
    /// Commands executed after registration.
    pub perform: Vec<String>,
    /// Automatically reconnect after network errors.
    pub reconnect: bool,
    /// Per-server proxy override.
    pub proxy: Option<ProxyConfig>,
    /// Wire encoding name (`utf-8`, `windows-1250`, `iso-8859-2`).
    pub encoding: String,
    /// Per-network max message payload bytes before splitting.
    pub byte_limit: usize,
    /// Channels to auto-join after registration (`#chan` or `#chan:key`).
    pub auto_join: Vec<String>,
}

impl ServerConfig {
    /// Creates a profile skeleton initialized with v2 defaults for the given id.
    #[must_use]
    pub fn with_defaults(id: impl Into<String>) -> Self {
        let id = id.into();
        Self {
            name: id.clone(),
            id,
            host: String::new(),
            port: 6697,
            tls: true,
            nick: String::new(),
            alt_nicks: Vec::new(),
            username: None,
            realname: None,
            sasl_username: None,
            sasl_password: None,
            sasl_mechanism: None,
            server_password: None,
            secret_store: SecretStore::File,
            autoconnect: false,
            perform: Vec::new(),
            reconnect: true,
            proxy: None,
            encoding: "utf-8".to_owned(),
            byte_limit: 400,
            auto_join: Vec::new(),
        }
    }

    /// Splits an `auto_join` entry into channel and optional key (`#chan:key`).
    #[must_use]
    pub fn split_auto_join(entry: &str) -> (&str, Option<&str>) {
        match entry.split_once(':') {
            Some((channel, key)) if !channel.is_empty() && !key.is_empty() => (channel, Some(key)),
            _ => (entry, None),
        }
    }
}

/// Top-level `zirc` application configuration (schema v2).
#[derive(Debug, Clone, PartialEq)]
pub struct AppConfig {
    /// Configuration schema version (current: [`CONFIG_SCHEMA_VERSION`]).
    pub schema_version: u32,
    /// `[general]` options.
    pub general: GeneralConfig,
    /// `[appearance]` options.
    pub appearance: AppearanceConfig,
    /// `[messages]` options.
    pub messages: MessagesConfig,
    /// `[notifications]` options.
    pub notifications: NotificationsConfig,
    /// `[shortcuts]` overrides.
    pub shortcuts: ShortcutsConfig,
    /// `[history]` options.
    pub history: HistoryConfig,
    /// `[privacy]` options.
    pub privacy: PrivacyConfig,
    /// `[advanced]` options.
    pub advanced: AdvancedConfig,
    /// Configured IRC networks.
    pub servers: Vec<ServerConfig>,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            schema_version: CONFIG_SCHEMA_VERSION,
            general: GeneralConfig::default(),
            appearance: AppearanceConfig::default(),
            messages: MessagesConfig::default(),
            notifications: NotificationsConfig::default(),
            shortcuts: ShortcutsConfig::default(),
            history: HistoryConfig::default(),
            privacy: PrivacyConfig::default(),
            advanced: AdvancedConfig::default(),
            servers: Vec::new(),
        }
    }
}

/// Single chat log record queued for the dedicated background writer thread.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LogRecord {
    /// Network profile identifier.
    pub network: String,
    /// Target channel or peer nickname.
    pub target: String,
    /// UTC Unix timestamp in seconds.
    pub timestamp_secs: u64,
    /// Formatted plain-text log line.
    pub line: String,
}

/// Persistence and configuration errors.
#[derive(Debug)]
pub enum StoreError {
    /// Underlying filesystem error.
    Io(std::io::Error),
    /// Invalid configuration syntax on a specific line.
    Parse {
        /// 1-based line number.
        line: usize,
        /// Human-readable error detail.
        message: String,
    },
    /// Rejected unsafe path component (path traversal attempt).
    UnsafePathComponent(String),
}

impl fmt::Display for StoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(err) => write!(f, "storage I/O error: {err}"),
            Self::Parse { line, message } => {
                write!(f, "configuration parse error at line {line}: {message}")
            }
            Self::UnsafePathComponent(name) => {
                write!(f, "rejected unsafe storage path component: {name}")
            }
        }
    }
}

impl std::error::Error for StoreError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(err) => Some(err),
            Self::Parse { .. } | Self::UnsafePathComponent(_) => None,
        }
    }
}

impl From<std::io::Error> for StoreError {
    fn from(value: std::io::Error) -> Self {
        Self::Io(value)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn secret_string_is_redacted_in_debug() {
        let secret = SecretString::new("super-secret-sasl-password");
        let debug_output = format!("{secret:?}");
        assert_eq!(debug_output, "[REDACTED]");
        assert!(!debug_output.contains("super-secret"));
        assert_eq!(secret.expose(), "super-secret-sasl-password");
    }
}
