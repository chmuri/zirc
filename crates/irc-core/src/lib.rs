//! Pure, deterministic IRC client domain model, state machines, scrollback,
//! search/fuzzy engines, and the typed `Command`/`Event` contract.
//!
//! This crate performs zero network or filesystem I/O and has zero external dependencies.

#![forbid(unsafe_code)]

pub mod autocomplete;
pub mod coalesce;
pub mod command;
pub mod export;
pub mod fuzzy;
pub mod human_errors;
pub mod scrollback;
pub mod search;
pub mod state;

use std::collections::BTreeMap;
use std::fmt;

pub use coalesce::MessageKind;
pub use export::ExportFormat;
pub use irc_format;
use irc_format::TextSpan;

/// Strongly typed identifier for a configured IRC server connection.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ServerId(pub u32);

/// Strongly typed identifier for a channel, DM, or server status buffer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ChannelId(pub u64);

/// Strongly typed, locally monotonic message identifier within a scrollback buffer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct MsgId(pub u64);

/// IRC server case-folding rule announced via `ISUPPORT (005) CASEMAPPING`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CaseMapping {
    /// RFC 1459 mapping (`[`/`{`, `]`/`}`, `\`/`|`, `~`/`^`).
    #[default]
    Rfc1459,
    /// Strict ASCII case folding.
    Ascii,
}

/// Canonical, case-folded nickname key for deterministic lookup, coalescing, and hashing.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct NickKey(String);

impl NickKey {
    /// Normalizes a raw IRC nickname according to the active server [`CaseMapping`].
    #[must_use]
    pub fn normalize(nick: &str, mapping: CaseMapping) -> Self {
        let mut out = String::with_capacity(nick.len());
        for ch in nick.chars() {
            let folded = match (mapping, ch) {
                (_, 'A'..='Z') => ch.to_ascii_lowercase(),
                (CaseMapping::Rfc1459, '[') => '{',
                (CaseMapping::Rfc1459, ']') => '}',
                (CaseMapping::Rfc1459, '\\') => '|',
                (CaseMapping::Rfc1459, '~') => '^',
                _ => ch,
            };
            out.push(folded);
        }
        Self(out)
    }

    /// Borrows the canonical normalized key.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// Structured reason why a server connection ended or failed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DisconnectReason {
    /// User initiated disconnect.
    UserRequested,
    /// TCP/DNS transport failure.
    NetworkError(String),
    /// TLS certificate or handshake failure.
    TlsError(String),
    /// SASL authentication rejected by server.
    SaslFailed,
    /// Ping watchdog timed out (half-open connection).
    PingTimeout,
    /// Server closed connection with an explicit message.
    ServerClosed(String),
}

/// Explicit connection state machine preventing illegal states.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConnectionState {
    /// Not connected and not attempting reconnection.
    Disconnected {
        /// Optional reason for the last disconnect.
        reason: Option<DisconnectReason>,
    },
    /// Opening TCP socket and performing TLS handshake.
    Connecting {
        /// 1-based attempt number.
        attempt: u32,
        /// Whether TLS is active for this connection.
        tls_enabled: bool,
    },
    /// Performing IRCv3 CAP and optional SASL negotiation.
    Negotiating {
        /// Whether `CAP LS 302` finished.
        cap_ls_done: bool,
        /// Whether SASL authentication is currently underway.
        sasl_in_progress: bool,
    },
    /// Fully registered (`001 RPL_WELCOME` received).
    Registered {
        /// Active server-confirmed nickname.
        current_nick: String,
        /// Active server `CASEMAPPING`.
        casemapping: CaseMapping,
    },
    /// Waiting on exponential backoff with jitter before reconnecting.
    Reconnecting {
        /// Next attempt number.
        attempt: u32,
        /// Delay before the next attempt in milliseconds.
        next_retry_ms: u64,
        /// Error that triggered reconnection.
        last_error: DisconnectReason,
    },
}

/// IRCv3 `+typing` indicator state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TypingState {
    /// Actively composing a message.
    Active,
    /// Paused composing.
    Paused,
    /// Stopped composing or sent the message.
    Done,
}

/// Delivery state of a locally sent chat message.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeliveryState {
    /// Sent to the server; awaiting an `echo-message` confirmation.
    Pending,
    /// Delivered: confirmed by an echo or optimistically accepted when the
    /// server did not negotiate `echo-message`.
    Sent,
    /// Rejected by the server, timed out while awaiting echo, or otherwise
    /// known not to have been delivered.
    Failed,
}

impl DeliveryState {
    /// Stable lowercase identifier used by the JSON/UI contract.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Sent => "sent",
            Self::Failed => "failed",
        }
    }
}

/// Severity level for human-friendly notices rendered in the UI.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NoticeSeverity {
    /// Informational status hint.
    Info,
    /// Recoverable warning.
    Warning,
    /// Actionable error.
    Error,
}

/// One-click suggested remediation presented alongside human-friendly error notices.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SuggestedAction {
    /// Switch to an alternative nickname (e.g. after `433 ERR_NICKNAMEINUSE`).
    UseAlternateNick(String),
    /// Trigger an immediate reconnect attempt.
    ReconnectNow(ServerId),
    /// Open network credentials dialog (e.g. after SASL `904`).
    EditCredentials(ServerId),
}

/// One entry returned by a server `LIST` reply (`RPL_LIST`, numeric 322).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChannelListEntry {
    /// Channel name as announced by the server (e.g. `#rust-pl`).
    pub name: String,
    /// Number of users currently in the channel.
    pub user_count: u32,
    /// Plain, sanitized channel topic (empty when unset).
    pub topic: String,
}

/// Compact sidebar summary for a channel or DM buffer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChannelSummary {
    /// Channel identifier.
    pub id: ChannelId,
    /// Display name (e.g. `#rust-pl` or `alice`).
    pub name: String,
    /// True for private messages (DM).
    pub is_direct: bool,
    /// True if pinned in the favorites section.
    pub is_favorite: bool,
    /// Unread message count since last `MarkRead`.
    pub unread_count: u32,
    /// Unread mention count.
    pub mention_count: u32,
    /// Active channel mode letters in sorted order (e.g. `imt`).
    pub modes: String,
    /// Number of members currently known for the channel.
    pub member_count: u32,
}

/// View projection for a channel member in the right-hand context panel.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MemberView {
    /// Canonical normalized nick key.
    pub key: NickKey,
    /// Displayed nickname preserving server casing.
    pub nick: String,
    /// Highest channel mode prefix (`~`, `&`, `@`, `%`, `+`), if any.
    pub highest_prefix: Option<char>,
    /// True when the user is marked away (`away-notify`).
    pub is_away: bool,
}

/// Subtype classification for [`MessageKind::System`] channel events.
///
/// The engine keeps the human-readable English fallback text in
/// [`ChatMessageView::spans`] and exposes this stable code alongside it so the
/// UI can pick event icons, filter/group events, and localize them later
/// (TASK-10.01) without parsing message text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SystemEventKind {
    /// A user joined a channel.
    Join,
    /// A user left a channel.
    Part,
    /// A user disconnected from the network.
    Quit,
    /// A user changed nickname.
    Nick,
    /// Channel or member mode changed.
    Mode,
    /// Channel topic changed.
    Topic,
    /// A user was kicked from a channel.
    Kick,
}

impl SystemEventKind {
    /// Stable lowercase identifier used by the JSON/UI contract.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Join => "join",
            Self::Part => "part",
            Self::Quit => "quit",
            Self::Nick => "nick",
            Self::Mode => "mode",
            Self::Topic => "topic",
            Self::Kick => "kick",
        }
    }
}

/// View projection of a single formatted chat message for the UI.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChatMessageView {
    /// Local monotonic ID.
    pub id: MsgId,
    /// Optional IRCv3 `msgid` tag.
    pub server_msgid: Option<String>,
    /// UTC timestamp in milliseconds since Unix epoch.
    pub timestamp_ms: u64,
    /// Sender display nickname.
    pub sender: String,
    /// Canonical sender key for coalescing and color hashing.
    pub sender_key: NickKey,
    /// Highest channel-mode prefix (`~`, `&`, `@`, `%`, `+`) for the sender, if known.
    pub sender_prefix: Option<char>,
    /// True when this message continues the preceding sender group.
    pub coalesced: bool,
    /// Buffer entry classification (chat, action, notice, system).
    pub kind: MessageKind,
    /// Channel/network event subtype when `kind == MessageKind::System`.
    ///
    /// `None` for ordinary messages and for status-buffer numerics, MOTD and
    /// server notices that are system entries but not one of the seven
    /// channel events.
    pub system_event: Option<SystemEventKind>,
    /// Optional machine-usable event detail: part/quit/kick reason, new nick
    /// for nickname changes, mode token string for mode changes, or plain
    /// topic text for topic changes. `None` when not applicable (e.g. join).
    pub system_detail: Option<String>,
    /// Formatted semantic text spans.
    pub spans: Vec<TextSpan>,
    /// Optional target `msgid` for `+draft/reply`.
    pub reply_to: Option<String>,
    /// Optional offline SVG avatar as a safe `data:image/svg+xml;...` URI.
    pub avatar_data_uri: Option<String>,
    /// Optional WCAG-verified `#rrggbb` nick color for the active theme.
    pub nick_color_hex: Option<String>,
    /// Delivery state for locally sent messages (`None` for incoming messages).
    pub delivery: Option<DeliveryState>,
}

/// Scope of a local scrollback search request.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SearchScope {
    /// Search only the target channel's scrollback (default).
    #[default]
    Channel,
    /// Search every channel/DM buffer on the target server.
    Server,
    /// Search every channel/DM buffer on all servers known to the engine.
    All,
}

impl SearchScope {
    /// Stable lowercase identifier used by the JSON/UI contract.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Channel => "channel",
            Self::Server => "server",
            Self::All => "all",
        }
    }
}

/// Single search hit in local scrollback.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SearchHit {
    /// Matched message identifier.
    pub msg_id: MsgId,
    /// Byte start offset within the full plain message text.
    pub match_start: usize,
    /// Byte end offset within the full plain message text.
    pub match_end: usize,
    /// Byte start offset of the match within [`SearchHit::snippet`].
    pub snippet_match_start: usize,
    /// Byte end offset of the match within [`SearchHit::snippet`].
    pub snippet_match_end: usize,
    /// UTF-8-safe plain-text excerpt (at most 120 bytes) around the match.
    pub snippet: String,
    /// Display nick of the message sender.
    pub sender: String,
    /// Message timestamp in Unix milliseconds.
    pub timestamp_ms: u64,
    /// Owning server when known (always set by the engine search handler).
    pub server_id: Option<ServerId>,
    /// Owning channel/DM buffer when known.
    pub channel_id: Option<ChannelId>,
    /// Human-readable channel/DM name when known.
    pub channel_name: Option<String>,
}

/// Entry kind returned by the `Ctrl+K` fuzzy quick-switcher.
///
/// The engine emits channels, direct messages, and whole networks. The UI uses
/// [`QuickSwitchKind::Settings`] for its local settings-section shortcuts; it
/// never travels over the engine wire contract.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QuickSwitchKind {
    /// Joined channel (`#name`).
    Channel,
    /// Direct-message buffer (nickname).
    DirectMessage,
    /// Whole IRC network (selects the server without opening a channel).
    Network,
    /// Local settings category shortcut (UI-only).
    Settings,
}

impl QuickSwitchKind {
    /// Stable lowercase identifier used by the JSON/UI contract.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Channel => "channel",
            Self::DirectMessage => "dm",
            Self::Network => "network",
            Self::Settings => "settings",
        }
    }
}

/// Ranked entry returned for the `Ctrl+K` fuzzy quick-switcher.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QuickSwitchItem {
    /// Owning server.
    pub server_id: ServerId,
    /// Target channel or DM; `ChannelId(0)` for a whole-network entry.
    pub channel_id: ChannelId,
    /// Entry kind (channel, DM, or network).
    pub kind: QuickSwitchKind,
    /// Displayed label.
    pub label: String,
    /// Human-readable owning network name (empty for local settings entries).
    pub server_name: String,
    /// Relevance score (higher is better).
    pub score: i32,
}

/// Secret-free server profile metadata delivered in the startup snapshot.
///
/// Maps a session-stable [`ServerId`] to the persisted profile identifier while
/// exposing only non-sensitive presentation fields (never passwords or keys).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UiServerProfile {
    /// Session-stable server identifier used by all engine events and commands.
    pub server_id: ServerId,
    /// Stable persisted configuration profile identifier.
    pub profile_id: String,
    /// Human-friendly display name.
    pub name: String,
    /// Server hostname.
    pub host: String,
    /// TCP port.
    pub port: u16,
    /// Whether TLS is enabled.
    pub tls: bool,
    /// Optional WCAG-verified `#rrggbb` monogram accent color for the active theme.
    pub accent_color: Option<String>,
    /// Optional WCAG-verified `#rrggbb` foreground color for `accent_color`.
    pub accent_fg: Option<String>,
    /// Preferred nickname.
    pub nick: String,
    /// Alternate nicknames tried after `433 ERR_NICKNAMEINUSE`.
    pub alt_nicks: Vec<String>,
    /// Optional `USER` username (ident).
    pub username: Option<String>,
    /// Optional `USER` real name.
    pub realname: Option<String>,
    /// Optional SASL account username.
    pub sasl_username: Option<String>,
    /// Optional SASL mechanism (`PLAIN` or `EXTERNAL`).
    pub sasl_mechanism: Option<String>,
    /// Whether a SASL password is stored for this profile (never the value itself).
    pub has_sasl_password: bool,
    /// Whether a server connection password is stored for this profile.
    pub has_server_password: bool,
    /// Whether the network connects automatically on startup.
    pub autoconnect: bool,
    /// Commands executed after registration.
    pub perform: Vec<String>,
    /// Automatic reconnect after network errors.
    pub reconnect: bool,
    /// Optional per-server proxy kind (`socks5` or `http`).
    pub proxy_kind: Option<String>,
    /// Optional per-server proxy host.
    pub proxy_host: Option<String>,
    /// Optional per-server proxy port.
    pub proxy_port: Option<u16>,
    /// Wire encoding name (`utf-8`, `windows-1250`, `iso-8859-2`).
    pub encoding: String,
    /// Per-network max message payload bytes before splitting.
    pub byte_limit: usize,
    /// Auto-join channel names without channel keys (`#chan`).
    pub auto_join: Vec<String>,
}

/// Per-capability IRCv3 negotiation toggles mirrored by the configuration schema.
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

impl CapToggles {
    /// Returns whether a given IRCv3 capability is allowed by current toggles.
    #[must_use]
    pub fn allows(&self, cap: &str) -> bool {
        match cap {
            "echo-message" => self.echo_message,
            "message-tags" => self.message_tags,
            "chathistory" => self.chathistory,
            "typing" => self.typing,
            "draft/reply" => self.draft_reply,
            "draft/react" => self.draft_react,
            "labeled-response" => self.labeled_response,
            "away-notify" => self.away_notify,
            _ => true,
        }
    }

    /// Applies a partial toggle patch, leaving unspecified toggles unchanged.
    pub fn apply_patch(&mut self, patch: &CapTogglePatch) {
        if let Some(value) = patch.echo_message {
            self.echo_message = value;
        }
        if let Some(value) = patch.message_tags {
            self.message_tags = value;
        }
        if let Some(value) = patch.chathistory {
            self.chathistory = value;
        }
        if let Some(value) = patch.typing {
            self.typing = value;
        }
        if let Some(value) = patch.draft_reply {
            self.draft_reply = value;
        }
        if let Some(value) = patch.draft_react {
            self.draft_react = value;
        }
        if let Some(value) = patch.labeled_response {
            self.labeled_response = value;
        }
        if let Some(value) = patch.away_notify {
            self.away_notify = value;
        }
    }
}

/// Partial update for `[general]`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct GeneralPatch {
    /// UI language code.
    pub language: Option<String>,
    /// Hide to tray instead of quitting.
    pub close_to_tray: Option<bool>,
    /// Enable OS autostart.
    pub autostart: Option<bool>,
    /// Confirm before closing active connections.
    pub confirm_close: Option<bool>,
    /// External link behavior.
    pub link_behavior: Option<String>,
}

/// Partial update for `[appearance]`.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct AppearancePatch {
    /// Visual theme identifier.
    pub theme: Option<String>,
    /// Message row density.
    pub density: Option<String>,
    /// Global UI scale multiplier (`0.75..=2.0`).
    pub font_scale: Option<f32>,
    /// Base UI font size in pixels.
    pub ui_font_size: Option<u32>,
    /// Chat font size in pixels.
    pub chat_font_size: Option<u32>,
    /// Timestamp format.
    pub time_format: Option<String>,
    /// Color nicknames.
    pub nick_colors: Option<bool>,
    /// Render avatars.
    pub avatars: Option<bool>,
    /// Panel visibility preference.
    pub panel_visibility: Option<String>,
    /// Render 1–3 emoji as jumbo glyphs.
    pub jumbo_emoji: Option<bool>,
    /// System/native emoji font style.
    pub emoji_style: Option<String>,
    /// Preferred skin-tone modifier.
    pub skin_tone: Option<String>,
}

/// Partial update for [`CapToggles`].
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct CapTogglePatch {
    /// `echo-message` toggle.
    pub echo_message: Option<bool>,
    /// `message-tags` toggle.
    pub message_tags: Option<bool>,
    /// `chathistory` toggle.
    pub chathistory: Option<bool>,
    /// `typing` toggle.
    pub typing: Option<bool>,
    /// `draft/reply` toggle.
    pub draft_reply: Option<bool>,
    /// `draft/react` toggle.
    pub draft_react: Option<bool>,
    /// `labeled-response` toggle.
    pub labeled_response: Option<bool>,
    /// `away-notify` toggle.
    pub away_notify: Option<bool>,
}

/// Partial update for `[messages]`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct MessagesPatch {
    /// Highlight keywords (replaces the full list when set).
    pub highlights: Option<Vec<String>>,
    /// Server event display mode.
    pub system_events: Option<String>,
    /// Enter-key send mode.
    pub enter_mode: Option<String>,
    /// Long message handling mode.
    pub long_message_mode: Option<String>,
    /// Render mIRC colors.
    pub mirc_colors: Option<bool>,
    /// Convert configured ASCII/text emoticons.
    pub auto_ascii_emotes: Option<bool>,
    /// Allow NSFW emotes in UI and presentation.
    pub show_nsfw_emotes: Option<bool>,
    /// Ignored nickname patterns (replaces the full list when set).
    pub ignored: Option<Vec<String>>,
    /// Default `/part` reason.
    pub default_part: Option<String>,
    /// Default `/quit` reason.
    pub default_quit: Option<String>,
    /// Per-capability negotiation toggles.
    pub caps: Option<CapTogglePatch>,
}

/// Partial update for `[notifications]`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct NotificationsPatch {
    /// Master toggle.
    pub enabled: Option<bool>,
    /// Mentions-only mode.
    pub mentions_only: Option<bool>,
    /// Direct message notifications.
    pub dm: Option<bool>,
    /// Notification sounds.
    pub sounds: Option<bool>,
    /// Do not disturb.
    pub dnd: Option<bool>,
    /// Badge counters.
    pub badge: Option<bool>,
    /// Suppress notifications while focused.
    pub active_window_suppress: Option<bool>,
}

/// Partial update for `[shortcuts]`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ShortcutsPatch {
    /// Complete replacement shortcut override map.
    pub overrides: Option<BTreeMap<String, String>>,
}

/// Partial update for a per-network history override.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct HistoryOverridePatch {
    /// Override logging enablement.
    pub logging: Option<bool>,
    /// Override retention window in days.
    pub retention_days: Option<u32>,
}

/// Partial update for `[history]`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct HistoryPatch {
    /// Enable chat logging.
    pub logging: Option<bool>,
    /// Retention window in days.
    pub retention_days: Option<u32>,
    /// Per-network overrides (replaces the full map when set).
    pub per_network: Option<BTreeMap<String, HistoryOverridePatch>>,
    /// Default export format.
    pub export_format: Option<String>,
}

/// Partial update for `[privacy]`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct PrivacyPatch {
    /// Enable/disable the global proxy.
    pub proxy_enabled: Option<bool>,
    /// Proxy protocol kind (`socks5` or `http`).
    pub proxy_kind: Option<String>,
    /// Proxy host.
    pub proxy_host: Option<String>,
    /// Proxy port (`1..=65535`).
    pub proxy_port: Option<u16>,
    /// TLS policy.
    pub tls_policy: Option<String>,
    /// Link previews (default off).
    pub previews: Option<bool>,
    /// Send typing notifications.
    pub send_typing: Option<bool>,
    /// Sanitize rendered content.
    pub sanitize: Option<bool>,
    /// Prefer the system keyring for server secrets (falls back to `0600` file).
    pub use_keyring: Option<bool>,
}

/// Secret-free snapshot of `[general]` settings for the settings screen.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UiGeneralSettings {
    /// UI language code (`pl` or `en`).
    pub language: String,
    /// Hide to tray instead of quitting.
    pub close_to_tray: bool,
    /// Register application for OS autostart.
    pub autostart: bool,
    /// Confirm before closing active connections.
    pub confirm_close: bool,
    /// External link handling (`browser`, `in-app`, `copy`).
    pub link_behavior: String,
}

/// Secret-free snapshot of `[appearance]` settings for the settings screen.
#[derive(Debug, Clone, PartialEq)]
pub struct UiAppearanceSettings {
    /// Visual theme identifier.
    pub theme: String,
    /// Message row density.
    pub density: String,
    /// Global UI scale multiplier.
    pub font_scale: f32,
    /// Base UI font size in pixels.
    pub ui_font_size: u32,
    /// Chat font size in pixels.
    pub chat_font_size: u32,
    /// Timestamp format (`24h` or `12h`).
    pub time_format: String,
    /// Color nicknames using the WCAG palette.
    pub nick_colors: bool,
    /// Render offline SVG avatars.
    pub avatars: bool,
    /// Panel visibility preference.
    pub panel_visibility: String,
    /// Render 1–3 emoji as jumbo glyphs.
    pub jumbo_emoji: bool,
    /// System/native emoji font style.
    pub emoji_style: String,
    /// Preferred skin-tone modifier.
    pub skin_tone: String,
}

/// Secret-free snapshot of `[messages]` settings for the settings screen.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UiMessagesSettings {
    /// Highlight keywords.
    pub highlights: Vec<String>,
    /// Server event display mode (`all`, `smart`, `hidden`).
    pub system_events: String,
    /// Enter-key send mode.
    pub enter_mode: String,
    /// Long message handling mode.
    pub long_message_mode: String,
    /// Render mIRC formatting codes.
    pub mirc_colors: bool,
    /// Convert configured ASCII/text emoticons.
    pub auto_ascii_emotes: bool,
    /// Allow NSFW emotes in UI and presentation.
    pub show_nsfw_emotes: bool,
    /// Ignored nickname patterns.
    pub ignored: Vec<String>,
    /// Default `/part` reason.
    pub default_part: String,
    /// Default `/quit` reason.
    pub default_quit: String,
    /// Per-capability negotiation toggles.
    pub caps: CapToggles,
}

/// Secret-free snapshot of `[notifications]` settings for the settings screen.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UiNotificationsSettings {
    /// Master toggle.
    pub enabled: bool,
    /// Mentions-only mode.
    pub mentions_only: bool,
    /// Direct message notifications.
    pub dm: bool,
    /// Notification sounds.
    pub sounds: bool,
    /// Do not disturb.
    pub dnd: bool,
    /// Badge counters.
    pub badge: bool,
    /// Suppress notifications while focused.
    pub active_window_suppress: bool,
}

/// Secret-free snapshot of `[shortcuts]` settings for the settings screen.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct UiShortcutsSettings {
    /// Shortcut override map (`action id -> key binding`).
    pub overrides: BTreeMap<String, String>,
}

/// Secret-free per-network history override view.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct UiHistoryOverrideView {
    /// Override logging enablement.
    pub logging: Option<bool>,
    /// Override retention window in days.
    pub retention_days: Option<u32>,
}

/// Secret-free snapshot of `[history]` settings for the settings screen.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UiHistorySettings {
    /// Enable chat logging to disk.
    pub logging: bool,
    /// Retention window in days.
    pub retention_days: u32,
    /// Per-network overrides keyed by network profile id.
    pub per_network: BTreeMap<String, UiHistoryOverrideView>,
    /// Default export format.
    pub export_format: String,
}

/// Secret-free proxy endpoint view.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UiProxySettings {
    /// Proxy protocol kind (`socks5` or `http`).
    pub kind: String,
    /// Proxy host.
    pub host: String,
    /// Proxy port.
    pub port: u16,
}

/// Secret-free snapshot of `[privacy]` settings for the settings screen.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UiPrivacySettings {
    /// Global proxy endpoint when enabled.
    pub proxy: Option<UiProxySettings>,
    /// TLS verification policy.
    pub tls_policy: String,
    /// Link previews (default off).
    pub previews: bool,
    /// Send typing notifications.
    pub send_typing: bool,
    /// Sanitize rendered content.
    pub sanitize: bool,
    /// Prefer the system keyring for server secrets.
    pub use_keyring: bool,
}

/// Secret-free snapshot of `[advanced]` settings for the settings screen.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UiAdvancedSettings {
    /// Raw protocol logging enabled.
    pub raw_log: bool,
    /// Diagnostic log level.
    pub log_level: String,
}

/// Secret-free server profile summary used by the settings screen.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UiSettingsServerProfile {
    /// Stable persisted profile identifier.
    pub profile_id: String,
    /// Human-friendly display name.
    pub name: String,
    /// Per-network max message payload bytes.
    pub byte_limit: usize,
}

/// Read-only filesystem locations shown in the settings screen.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct UiSettingsPaths {
    /// Configuration directory.
    pub config_dir: String,
    /// Data directory.
    pub data_dir: String,
    /// Chat logs directory.
    pub logs_dir: String,
    /// Exports directory.
    pub exports_dir: String,
}

/// Complete secret-free configuration view consumed by the settings screen.
///
/// Delivered in `Event::SettingsSnapshot` at startup and after every persisted
/// configuration update. Passwords, channel keys, and server secrets are never
/// included.
#[derive(Debug, Clone, PartialEq)]
pub struct UiSettingsView {
    /// `[general]` settings.
    pub general: UiGeneralSettings,
    /// `[appearance]` settings.
    pub appearance: UiAppearanceSettings,
    /// `[messages]` settings.
    pub messages: UiMessagesSettings,
    /// `[notifications]` settings.
    pub notifications: UiNotificationsSettings,
    /// `[shortcuts]` settings.
    pub shortcuts: UiShortcutsSettings,
    /// `[history]` settings.
    pub history: UiHistorySettings,
    /// `[privacy]` settings.
    pub privacy: UiPrivacySettings,
    /// `[advanced]` settings.
    pub advanced: UiAdvancedSettings,
    /// Secret-free server profile summaries.
    pub servers: Vec<UiSettingsServerProfile>,
    /// Read-only filesystem locations.
    pub paths: UiSettingsPaths,
    /// Whether `secret-tool` is available on this system.
    pub keyring_available: bool,
    /// Non-fatal keyring warnings (never contain secrets).
    pub keyring_warnings: Vec<String>,
}

/// Partial update for `[advanced]`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct AdvancedPatch {
    /// Raw protocol logging.
    pub raw_log: Option<bool>,
    /// Diagnostic log level.
    pub log_level: Option<String>,
}

/// Partial update for an existing `[server.<id>]` profile.
#[derive(Clone, PartialEq, Eq, Default)]
pub struct ServerPatch {
    /// Existing server profile identifier (required).
    pub id: String,
    /// Display name.
    pub name: Option<String>,
    /// Server hostname.
    pub host: Option<String>,
    /// TCP port.
    pub port: Option<u16>,
    /// TLS enablement.
    pub tls: Option<bool>,
    /// Primary nickname.
    pub nick: Option<String>,
    /// Alternate nicknames.
    pub alt_nicks: Option<Vec<String>>,
    /// `USER` username.
    pub username: Option<String>,
    /// `USER` real name.
    pub realname: Option<String>,
    /// SASL username.
    pub sasl_username: Option<String>,
    /// SASL password (redacted in `Debug`).
    pub sasl_password: Option<String>,
    /// SASL mechanism.
    pub sasl_mechanism: Option<String>,
    /// Server connection password (redacted in `Debug`).
    pub server_password: Option<String>,
    /// Auto-connect on startup.
    pub autoconnect: Option<bool>,
    /// Commands executed after registration.
    pub perform: Option<Vec<String>>,
    /// Automatic reconnect.
    pub reconnect: Option<bool>,
    /// Enable the per-server proxy.
    pub proxy_enabled: Option<bool>,
    /// Per-server proxy kind.
    pub proxy_kind: Option<String>,
    /// Per-server proxy host.
    pub proxy_host: Option<String>,
    /// Per-server proxy port.
    pub proxy_port: Option<u16>,
    /// Wire encoding name.
    pub encoding: Option<String>,
    /// Max message payload bytes.
    pub byte_limit: Option<usize>,
    /// Channels to auto-join (`#chan` or `#chan:key`).
    pub auto_join: Option<Vec<String>>,
}

impl fmt::Debug for ServerPatch {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let redact = |value: &Option<String>| value.as_ref().map(|_| "[REDACTED]");
        f.debug_struct("ServerPatch")
            .field("id", &self.id)
            .field("name", &self.name)
            .field("host", &self.host)
            .field("port", &self.port)
            .field("tls", &self.tls)
            .field("nick", &self.nick)
            .field("alt_nicks", &self.alt_nicks)
            .field("username", &self.username)
            .field("realname", &self.realname)
            .field("sasl_username", &self.sasl_username)
            .field("sasl_password", &redact(&self.sasl_password))
            .field("sasl_mechanism", &self.sasl_mechanism)
            .field("server_password", &redact(&self.server_password))
            .field("autoconnect", &self.autoconnect)
            .field("perform", &self.perform)
            .field("reconnect", &self.reconnect)
            .field("proxy_enabled", &self.proxy_enabled)
            .field("proxy_kind", &self.proxy_kind)
            .field("proxy_host", &self.proxy_host)
            .field("proxy_port", &self.proxy_port)
            .field("encoding", &self.encoding)
            .field("byte_limit", &self.byte_limit)
            .field("auto_join", &self.auto_join)
            .finish()
    }
}

impl ServerPatch {
    /// Validates enum choices, ranges, lengths, and control characters.
    ///
    /// # Errors
    ///
    /// Returns a human-readable, secret-free description of the first invalid field.
    pub fn validate(&self) -> Result<(), String> {
        validate_server_patch(self)
    }
}

/// Partial configuration update carried by [`Command::UpdateConfig`].
///
/// Every section is optional and every field inside a section is optional, so
/// callers send only changed values. Validation is performed by
/// [`ConfigPatch::validate`] before the engine applies or persists the patch.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct ConfigPatch {
    /// `[general]` updates.
    pub general: Option<GeneralPatch>,
    /// `[appearance]` updates.
    pub appearance: Option<AppearancePatch>,
    /// `[messages]` updates.
    pub messages: Option<MessagesPatch>,
    /// `[notifications]` updates.
    pub notifications: Option<NotificationsPatch>,
    /// `[shortcuts]` updates.
    pub shortcuts: Option<ShortcutsPatch>,
    /// `[history]` updates.
    pub history: Option<HistoryPatch>,
    /// `[privacy]` updates.
    pub privacy: Option<PrivacyPatch>,
    /// `[advanced]` updates.
    pub advanced: Option<AdvancedPatch>,
    /// Per-server profile updates.
    pub servers: Vec<ServerPatch>,
}

impl ConfigPatch {
    /// Validates enums, numeric ranges, and identifier constraints.
    ///
    /// # Errors
    ///
    /// Returns a human-readable, secret-free description of the first invalid field.
    pub fn validate(&self) -> Result<(), String> {
        if let Some(general) = &self.general {
            if let Some(language) = &general.language {
                validate_choice("language", language, &["pl", "en"])?;
            }
            if let Some(behavior) = &general.link_behavior {
                validate_choice("link_behavior", behavior, &["browser", "in-app", "copy"])?;
            }
        }
        if let Some(appearance) = &self.appearance {
            if let Some(theme) = &appearance.theme {
                validate_choice(
                    "theme",
                    theme,
                    &["dark", "light", "slate", "high-contrast", "system"],
                )?;
            }
            if let Some(density) = &appearance.density {
                validate_choice("density", density, &["cozy", "compact", "classic"])?;
            }
            if let Some(scale) = appearance.font_scale {
                if !scale.is_finite() || !(0.75..=2.0).contains(&scale) {
                    return Err("font_scale must be between 0.75 and 2.0".to_owned());
                }
            }
            if let Some(size) = appearance.ui_font_size {
                if !(8..=32).contains(&size) {
                    return Err("ui_font_size must be between 8 and 32".to_owned());
                }
            }
            if let Some(size) = appearance.chat_font_size {
                if !(8..=32).contains(&size) {
                    return Err("chat_font_size must be between 8 and 32".to_owned());
                }
            }
            if let Some(time_format) = &appearance.time_format {
                validate_choice("time_format", time_format, &["24h", "12h"])?;
            }
            if let Some(panel) = &appearance.panel_visibility {
                validate_choice("panel_visibility", panel, &["both", "sidebar", "chat"])?;
            }
        }
        if let Some(messages) = &self.messages {
            if let Some(events) = &messages.system_events {
                validate_choice("system_events", events, &["all", "smart", "hidden"])?;
            }
            if let Some(enter) = &messages.enter_mode {
                validate_choice(
                    "enter_mode",
                    enter,
                    &["enter-to-send", "ctrl-enter-to-send"],
                )?;
            }
            if let Some(long) = &messages.long_message_mode {
                validate_choice("long_message_mode", long, &["auto-split", "block"])?;
            }
            if let Some(list) = &messages.highlights {
                validate_string_list("highlights", list, 128, 256)?;
            }
            if let Some(list) = &messages.ignored {
                validate_string_list("ignored", list, 256, 256)?;
            }
            if let Some(part) = &messages.default_part {
                validate_text("default_part", part, 1024)?;
            }
            if let Some(quit) = &messages.default_quit {
                validate_text("default_quit", quit, 1024)?;
            }
        }
        if let Some(shortcuts) = &self.shortcuts {
            if let Some(overrides) = &shortcuts.overrides {
                if overrides.len() > 256 {
                    return Err("shortcuts.overrides exceeds 256 entries".to_owned());
                }
                for (action, keys) in overrides {
                    validate_text("shortcut action", action, 128)?;
                    validate_text("shortcut binding", keys, 128)?;
                    if action.is_empty() || keys.is_empty() {
                        return Err("shortcut action and binding must not be empty".to_owned());
                    }
                }
            }
        }
        if let Some(history) = &self.history {
            if let Some(days) = history.retention_days {
                validate_retention(days)?;
            }
            if let Some(format) = &history.export_format {
                validate_choice("export_format", format, &["txt", "json", "markdown"])?;
            }
            if let Some(per_network) = &history.per_network {
                if per_network.len() > 64 {
                    return Err("history.per_network exceeds 64 entries".to_owned());
                }
                for (network, over) in per_network {
                    validate_text("history network", network, 128)?;
                    if network.is_empty() {
                        return Err("history network id must not be empty".to_owned());
                    }
                    if let Some(days) = over.retention_days {
                        validate_retention(days)?;
                    }
                }
            }
        }
        if let Some(privacy) = &self.privacy {
            if let Some(kind) = &privacy.proxy_kind {
                validate_choice("proxy_kind", kind, &["socks5", "http"])?;
            }
            if let Some(host) = &privacy.proxy_host {
                validate_text("proxy_host", host, 255)?;
                if privacy.proxy_enabled == Some(true) && host.trim().is_empty() {
                    return Err("proxy_host must not be empty when proxy is enabled".to_owned());
                }
            }
            if let Some(port) = privacy.proxy_port {
                if port == 0 {
                    return Err("proxy_port must be between 1 and 65535".to_owned());
                }
            }
            if let Some(policy) = &privacy.tls_policy {
                validate_choice("tls_policy", policy, &["verify", "accept-self-signed"])?;
            }
        }
        if let Some(advanced) = &self.advanced {
            if let Some(level) = &advanced.log_level {
                validate_choice("log_level", level, &["error", "warn", "info", "debug"])?;
            }
        }
        if self.servers.len() > 64 {
            return Err("servers patch exceeds 64 entries".to_owned());
        }
        for server in &self.servers {
            validate_server_patch(server)?;
        }
        Ok(())
    }

    /// Returns `true` when the patch contains no changes at all.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.general.is_none()
            && self.appearance.is_none()
            && self.messages.is_none()
            && self.notifications.is_none()
            && self.shortcuts.is_none()
            && self.history.is_none()
            && self.privacy.is_none()
            && self.advanced.is_none()
            && self.servers.is_empty()
    }
}

fn validate_choice(field: &str, value: &str, allowed: &[&str]) -> Result<(), String> {
    if allowed.contains(&value) {
        Ok(())
    } else {
        Err(format!(
            "invalid {field} value '{value}' (expected one of: {})",
            allowed.join(", ")
        ))
    }
}

fn validate_text(field: &str, value: &str, max_len: usize) -> Result<(), String> {
    if value.len() > max_len {
        return Err(format!("{field} exceeds maximum length of {max_len} bytes"));
    }
    if value.contains(['\r', '\n', '\0']) {
        return Err(format!("{field} contains forbidden control characters"));
    }
    Ok(())
}

fn validate_string_list(
    field: &str,
    list: &[String],
    max_item_len: usize,
    max_items: usize,
) -> Result<(), String> {
    if list.len() > max_items {
        return Err(format!("{field} exceeds maximum of {max_items} entries"));
    }
    for item in list {
        validate_text(field, item, max_item_len)?;
    }
    Ok(())
}

fn validate_server_patch(server: &ServerPatch) -> Result<(), String> {
    validate_text("server id", &server.id, 128)?;
    if server.id.is_empty() {
        return Err("server patch id must not be empty".to_owned());
    }
    for (field, value) in [
        ("name", &server.name),
        ("host", &server.host),
        ("nick", &server.nick),
        ("username", &server.username),
        ("realname", &server.realname),
        ("sasl_username", &server.sasl_username),
        ("sasl_password", &server.sasl_password),
        ("sasl_mechanism", &server.sasl_mechanism),
        ("server_password", &server.server_password),
        ("proxy_host", &server.proxy_host),
    ] {
        if let Some(text) = value {
            validate_text(field, text, 1024)?;
        }
    }
    if let Some(port) = server.port {
        if port == 0 {
            return Err("server port must be between 1 and 65535".to_owned());
        }
    }
    if let Some(port) = server.proxy_port {
        if port == 0 {
            return Err("server proxy_port must be between 1 and 65535".to_owned());
        }
    }
    if let Some(kind) = &server.proxy_kind {
        validate_choice("proxy_kind", kind, &["socks5", "http"])?;
    }
    if let Some(mechanism) = &server.sasl_mechanism {
        if !mechanism.is_empty() {
            let upper = mechanism.to_ascii_uppercase();
            validate_choice("sasl_mechanism", &upper, &["PLAIN", "EXTERNAL"])?;
        }
    }
    if let Some(encoding) = &server.encoding {
        validate_choice(
            "encoding",
            encoding,
            &["utf-8", "windows-1250", "iso-8859-2"],
        )?;
    }
    if let Some(limit) = server.byte_limit {
        if !(1..=4096).contains(&limit) {
            return Err("byte_limit must be between 1 and 4096".to_owned());
        }
    }
    if let Some(list) = &server.alt_nicks {
        validate_string_list("alt_nicks", list, 128, 32)?;
    }
    if let Some(list) = &server.perform {
        validate_string_list("perform", list, 512, 64)?;
        for entry in list {
            if entry.chars().any(char::is_control) {
                return Err("perform entries must not contain control characters".to_owned());
            }
        }
    }
    if let Some(list) = &server.auto_join {
        validate_string_list("auto_join", list, 256, 256)?;
        for entry in list {
            if entry.is_empty() {
                return Err("auto_join entries must not be empty".to_owned());
            }
        }
    }
    Ok(())
}

fn validate_retention(days: u32) -> Result<(), String> {
    if (1..=3650).contains(&days) {
        Ok(())
    } else {
        Err("retention_days must be between 1 and 3650".to_owned())
    }
}

/// Persisted window geometry carried by [`Event::UiStateSnapshot`] (logical pixels).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UiWindowGeometry {
    /// Logical window width in pixels.
    pub width: u32,
    /// Logical window height in pixels.
    pub height: u32,
    /// Logical outer X position when known.
    pub x: Option<i32>,
    /// Logical outer Y position when known.
    pub y: Option<i32>,
    /// Last known maximized state when known.
    pub maximized: Option<bool>,
}

impl Default for UiWindowGeometry {
    fn default() -> Self {
        Self {
            width: 1200,
            height: 800,
            x: None,
            y: None,
            maximized: None,
        }
    }
}

/// Startup snapshot of persisted UI session state (`state_dir/ui-state.conf`).
///
/// Carries window geometry, panel layout, collapsed sections, rail ordering,
/// the last active conversation, and unsent per-channel drafts (already
/// sanitized: max 400 bytes each, secrets-bearing slash commands removed).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct UiStateSnapshot {
    /// Window size/position state.
    pub window: UiWindowGeometry,
    /// Sidebar width in logical pixels.
    pub sidebar_width: Option<u32>,
    /// Context panel width in logical pixels.
    pub context_width: Option<u32>,
    /// Sidebar collapsed state.
    pub sidebar_collapsed: Option<bool>,
    /// Context panel collapsed state.
    pub context_collapsed: Option<bool>,
    /// Collapsed sidebar section keys.
    pub collapsed_sections: Vec<String>,
    /// Rail ordering by server identifier.
    pub rail_order: Vec<String>,
    /// Last active conversation `(server_id, channel_id)`.
    pub last_channel: Option<(ServerId, ChannelId)>,
    /// Unsent drafts keyed by `server_id:channel_id`.
    pub drafts: BTreeMap<String, String>,
    /// Optional last known density (config takes precedence at startup).
    pub density: Option<String>,
    /// Optional last known theme (config takes precedence at startup).
    pub theme: Option<String>,
    /// Ostatnio używane aliasy emoji/emotes.
    pub emoji_recent: Vec<String>,
    /// Ulubione aliasy emoji/emotes.
    pub emoji_favorites: Vec<String>,
}

/// Partial UI session state update sent from the frontend (`save_ui_state`).
///
/// Window geometry is owned by the desktop host and never accepted from the
/// frontend. Drafts are persisted separately via `draft_changed` frames.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct UiStatePatch {
    /// Sidebar width in logical pixels.
    pub sidebar_width: Option<u32>,
    /// Context panel width in logical pixels.
    pub context_width: Option<u32>,
    /// Sidebar collapsed state.
    pub sidebar_collapsed: Option<bool>,
    /// Context panel collapsed state.
    pub context_collapsed: Option<bool>,
    /// Collapsed sidebar section keys.
    pub collapsed_sections: Option<Vec<String>>,
    /// Rail ordering by server identifier.
    pub rail_order: Option<Vec<String>>,
    /// Last active conversation; `Some(None)` clears it explicitly.
    pub last_channel: Option<Option<(ServerId, ChannelId)>>,
    /// Replace the persisted recent emoji list when present.
    pub emoji_recent: Option<Vec<String>>,
    /// Replace the persisted favorite emoji list when present.
    pub emoji_favorites: Option<Vec<String>>,
}

/// Direction of a raw IRC protocol line captured by the diagnostics raw log.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RawLogDirection {
    /// Line received from the server.
    In,
    /// Line sent to the server.
    Out,
}

impl RawLogDirection {
    /// Returns the lowercase wire token used by the JSON UI codec.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::In => "in",
            Self::Out => "out",
        }
    }
}

/// One sanitized raw IRC protocol line stored in the bounded diagnostics ring buffer.
///
/// Lines containing authentication secrets (`PASS`, `AUTHENTICATE`) are
/// redacted with `[REDACTED]` before entering the buffer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawLogEntry {
    /// Server connection that produced the line.
    pub server_id: ServerId,
    /// Whether the line was received or sent.
    pub direction: RawLogDirection,
    /// Control-safe, length-limited line text (secrets already redacted).
    pub line: String,
    /// Wall-clock timestamp in milliseconds since the Unix epoch.
    pub timestamp_ms: u64,
}

/// Strongly typed commands sent from `irc-ui` to the engine coordinator.
#[derive(Debug, Clone, PartialEq)]
pub enum Command {
    /// Establish connection to a configured server.
    ConnectServer {
        /// Server identifier.
        server_id: ServerId,
    },
    /// Disconnect from a server with an optional QUIT message.
    DisconnectServer {
        /// Server identifier.
        server_id: ServerId,
        /// Optional quit reason.
        reason: Option<String>,
    },
    /// Send a chat message (optionally replying to an IRCv3 `msgid`).
    SendMessage {
        /// Target server.
        server_id: ServerId,
        /// Target channel or DM.
        channel_id: ChannelId,
        /// Raw user text.
        text: String,
        /// Optional `+draft/reply` target `msgid`.
        reply_to: Option<String>,
    },
    /// Emit an IRCv3 `+typing` notification.
    SendTyping {
        /// Target server.
        server_id: ServerId,
        /// Target channel.
        channel_id: ChannelId,
        /// Typing state.
        state: TypingState,
    },
    /// Toggle an IRCv3 `+draft/react` reaction emoji.
    SendReaction {
        /// Target server.
        server_id: ServerId,
        /// Target channel.
        channel_id: ChannelId,
        /// Target message `msgid`.
        target_msgid: String,
        /// Emoji glyph.
        emoji: String,
    },
    /// Execute a slash command (`/join`, `/nick`, `/me`, etc.).
    ExecuteSlashCommand {
        /// Active server.
        server_id: ServerId,
        /// Active channel if any.
        channel_id: Option<ChannelId>,
        /// Raw slash input line.
        raw_input: String,
    },
    /// Join a channel.
    JoinChannel {
        /// Target server.
        server_id: ServerId,
        /// Channel name (e.g. `#rust-pl`).
        name: String,
        /// Optional channel key.
        key: Option<String>,
    },
    /// Request the server channel list (`LIST [mask]`).
    ListChannels {
        /// Target server.
        server_id: ServerId,
        /// Optional server-side channel mask/filter.
        filter: Option<String>,
    },
    /// Leave a channel.
    PartChannel {
        /// Target server.
        server_id: ServerId,
        /// Target channel.
        channel_id: ChannelId,
        /// Optional part reason.
        reason: Option<String>,
    },
    /// Request a virtualized slice of scrollback around an anchor message.
    RequestHistoryWindow {
        /// Target server.
        server_id: ServerId,
        /// Target channel.
        channel_id: ChannelId,
        /// Optional anchor message ID (`None` means latest window).
        anchor: Option<MsgId>,
        /// Maximum messages to return.
        limit: usize,
    },
    /// Open the thread rooted at a local message in a channel buffer.
    ///
    /// `msg_id` is the local monotonic [`MsgId`] exposed by
    /// [`ChatMessageView::id`]; the engine resolves the source message from its
    /// scrollback and returns it with all flat descendants via
    /// [`Event::ThreadLoaded`].
    OpenThread {
        /// Correlation ID for matching UI responses.
        request_id: u64,
        /// Target server.
        server_id: ServerId,
        /// Target channel or DM buffer.
        channel_id: ChannelId,
        /// Local message ID of the thread root.
        msg_id: MsgId,
    },
    /// Search local scrollback history.
    SearchChannel {
        /// Correlation ID for matching UI responses.
        request_id: u64,
        /// Target server.
        server_id: ServerId,
        /// Target channel (used by [`SearchScope::Channel`]; also anchors
        /// network/all searches in the UI).
        channel_id: ChannelId,
        /// Search scope (channel, server, or all servers).
        scope: SearchScope,
        /// Search needle.
        query: String,
        /// Maximum results.
        limit: usize,
    },
    /// Query the `Ctrl+K` fuzzy quick-switcher.
    QuickSwitchQuery {
        /// Search pattern.
        query: String,
        /// Maximum results.
        limit: usize,
    },
    /// Advance read marker up to `up_to`.
    MarkRead {
        /// Target server.
        server_id: ServerId,
        /// Target channel.
        channel_id: ChannelId,
        /// Highest read message ID.
        up_to: MsgId,
    },
    /// Pin or unpin a channel/DM in the favorites section.
    ToggleFavorite {
        /// Target server.
        server_id: ServerId,
        /// Target channel or DM buffer.
        channel_id: ChannelId,
        /// Explicit target state; `None` toggles the current state.
        favorite: Option<bool>,
    },
    /// Mute or unmute notifications for a channel/DM.
    ToggleMute {
        /// Target server.
        server_id: ServerId,
        /// Target channel or DM buffer.
        channel_id: ChannelId,
        /// Explicit target state; `None` toggles the current state.
        muted: Option<bool>,
    },
    /// Switch active channel focus.
    SetActiveChannel {
        /// Target server.
        server_id: ServerId,
        /// Target channel.
        channel_id: ChannelId,
    },
    /// Apply a validated partial configuration update and persist it.
    UpdateConfig {
        /// Partial configuration change (boxed to keep `Command` compact).
        patch: Box<ConfigPatch>,
    },
    /// Create or update a single server profile and persist it.
    SaveServer {
        /// Existing session server identifier when editing; `None` for a new network.
        server_id: Option<ServerId>,
        /// Server profile patch (boxed to keep `Command` compact).
        patch: Box<ServerPatch>,
    },
    /// Export a channel's local scrollback to TXT, JSON, or Markdown.
    ExportChannel {
        /// Target server.
        server_id: ServerId,
        /// Target channel or DM buffer.
        channel_id: ChannelId,
        /// Output format.
        format: ExportFormat,
    },
    /// Request a snapshot of the bounded diagnostics raw log buffer.
    ///
    /// All filters are optional; omitted fields match every entry. The engine
    /// replies with [`Event::RawLogLines`] chunked by the JSON codec.
    RequestRawLog {
        /// Correlation ID echoed back in [`Event::RawLogLines`].
        request_id: u64,
        /// Restrict to a single server when set.
        server_id: Option<ServerId>,
        /// Restrict to inbound or outbound lines when set.
        direction: Option<RawLogDirection>,
        /// Case-insensitive command token prefix (e.g. `PRIVMSG`).
        command: Option<String>,
        /// Maximum number of most recent matching entries to return (capped at 1000).
        limit: Option<usize>,
    },
    /// Re-emit the current session state to a freshly loaded frontend.
    ///
    /// The desktop host sends this after the WebView reloads so the new page
    /// receives the current connection states, channel lists, topics, and
    /// member lists without reconnecting to the servers.
    ResyncUi,
    /// Clear all local scrollback buffers (settings "Clear history" action).
    ClearHistory,
    /// Request graceful shutdown of all network and logging threads.
    Shutdown,
}

/// Safe custom emoji pack entry sent from the desktop host to the UI.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CustomEmojiEntrySnapshot {
    /// Opaque, bounded emote identifier accepted by the asset resolver.
    pub id: String,
    /// Shortcode alias, for example `party_cat`.
    pub alias: String,
    /// Label for picker/search, never an HTML fragment.
    pub label: String,
    /// MIME type verified by `irc-store` (`image/png`, `image/webp`, `image/gif`, `image/svg+xml`).
    pub mime: String,
    /// Explicit 18+/NSFW declaration for UI filtering.
    pub nsfw: bool,
}

/// Safe custom emoji pack snapshot sent from the desktop host to the UI.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CustomEmojiPackSnapshot {
    /// Opaque pack identifier.
    pub id: String,
    /// Plain display name.
    pub name: String,
    /// Explicit 18+/NSFW declaration inherited by entries.
    pub nsfw: bool,
    /// Bounded entries (maximum 256 per pack).
    pub entries: Vec<CustomEmojiEntrySnapshot>,
}

/// Strongly typed events emitted by the engine to `irc-ui`.
#[derive(Debug, Clone, PartialEq)]
pub enum Event {
    /// Server connection state transitioned.
    ServerStateChanged {
        /// Server identifier.
        server_id: ServerId,
        /// New state.
        state: ConnectionState,
    },
    /// Transport security and measured keep-alive latency for a server.
    ServerNetworkStatus {
        /// Server identifier.
        server_id: ServerId,
        /// Last measured keep-alive `PING`/`PONG` round-trip time in milliseconds.
        rtt_ms: Option<u64>,
        /// Whether the connection uses TLS.
        tls_enabled: bool,
    },
    /// Full or updated channel summary list for a server.
    ChannelListUpdated {
        /// Server identifier.
        server_id: ServerId,
        /// Ordered channels and DMs.
        channels: Vec<ChannelSummary>,
    },
    /// Results of a server `LIST` request (`RPL_LIST` 322 / `RPL_LISTEND` 323).
    ///
    /// The JSON codec chunks large lists into multiple frames of at most 200
    /// entries; only the final frame carries `done: true`.
    ChannelListResults {
        /// Server identifier.
        server_id: ServerId,
        /// Channel entries accumulated for this request.
        channels: Vec<ChannelListEntry>,
        /// Whether the server finished the list (`RPL_LISTEND`) or the request timed out.
        done: bool,
        /// Whether the server list exceeded the engine ceiling and was truncated.
        truncated: bool,
    },
    /// Runtime notification mute state for one channel/DM buffer changed.
    ///
    /// Kept separate from [`ChannelSummary`] so existing struct constructors
    /// outside the sidebar task stay source-compatible.
    ChannelMuteChanged {
        /// Server identifier.
        server_id: ServerId,
        /// Channel or DM identifier.
        channel_id: ChannelId,
        /// Whether notifications for this buffer are muted.
        muted: bool,
    },
    /// Batch of appended chat messages for a single channel.
    MessagesAppended {
        /// Server identifier.
        server_id: ServerId,
        /// Channel identifier.
        channel_id: ChannelId,
        /// Newly appended message views.
        messages: Vec<ChatMessageView>,
        /// Unread count increment.
        unread_delta: u32,
        /// Mention count increment.
        mention_delta: u32,
    },
    /// Response to [`Command::RequestHistoryWindow`] or a completed `chathistory` batch.
    HistoryWindowLoaded {
        /// Server identifier.
        server_id: ServerId,
        /// Channel identifier.
        channel_id: ChannelId,
        /// Windowed messages (oldest to newest).
        messages: Vec<ChatMessageView>,
        /// Whether older history exists locally or remotely.
        has_more_before: bool,
        /// Highest message ID marked as read for the channel.
        ///
        /// The UI places the unread separator before the first message whose
        /// ID is greater than this marker. `None` means no read marker yet.
        read_marker: Option<MsgId>,
    },
    /// Response to [`Command::OpenThread`].
    ///
    /// `root` is the source message (or `None` when the local scrollback no
    /// longer contains `msg_id`). `replies` is a flat, chronological list of
    /// all descendants (replies to replies included), capped by the engine and
    /// chunked by the JSON codec with the same `request_id`.
    ThreadLoaded {
        /// Correlation ID from [`Command::OpenThread`].
        request_id: u64,
        /// Server identifier.
        server_id: ServerId,
        /// Channel or DM identifier.
        channel_id: ChannelId,
        /// Source message view, if still present in local scrollback.
        root: Option<ChatMessageView>,
        /// Flat reply list (oldest to newest).
        replies: Vec<ChatMessageView>,
    },
    /// Delivery state of an existing outgoing message changed.
    MessageDeliveryUpdated {
        /// Server identifier.
        server_id: ServerId,
        /// Channel identifier.
        channel_id: ChannelId,
        /// Local message identifier.
        msg_id: MsgId,
        /// Server-assigned `msgid` learned from the echo, if any.
        server_msgid: Option<String>,
        /// New delivery state.
        delivery: DeliveryState,
    },
    /// Updated reaction tally for a message.
    ReactionUpdated {
        /// Server identifier.
        server_id: ServerId,
        /// Channel identifier.
        channel_id: ChannelId,
        /// Target `msgid`.
        target_msgid: String,
        /// Emoji glyph.
        emoji: String,
        /// Total distinct reactors.
        count: u32,
        /// Whether the local user reacted with this emoji.
        reacted_by_me: bool,
    },
    /// Channel topic changed.
    TopicChanged {
        /// Server identifier.
        server_id: ServerId,
        /// Channel identifier.
        channel_id: ChannelId,
        /// Formatted topic spans.
        topic_spans: Vec<TextSpan>,
        /// Optional nick of the setter.
        set_by: Option<String>,
    },
    /// Incremental membership update for a channel.
    MembersDelta {
        /// Server identifier.
        server_id: ServerId,
        /// Channel identifier.
        channel_id: ChannelId,
        /// Newly joined members.
        added: Vec<MemberView>,
        /// Departed member keys.
        removed: Vec<NickKey>,
        /// Updated members (rank or away status changed).
        updated: Vec<MemberView>,
    },
    /// Currently typing nicknames for a channel.
    TypingUpdated {
        /// Server identifier.
        server_id: ServerId,
        /// Channel identifier.
        channel_id: ChannelId,
        /// Active typers.
        active_typers: Vec<String>,
    },
    /// Local scrollback search response.
    SearchResults {
        /// Matching request ID.
        request_id: u64,
        /// Ordered hits.
        hits: Vec<SearchHit>,
    },
    /// Quick-switcher ranked results.
    QuickSwitchResults {
        /// Ranked items.
        items: Vec<QuickSwitchItem>,
    },
    /// Human-friendly alert or actionable error notice.
    UserFriendlyNotice {
        /// Optional associated server.
        server_id: Option<ServerId>,
        /// Notice severity.
        severity: NoticeSeverity,
        /// Concise title.
        title: String,
        /// Plain-language explanation.
        body: String,
        /// Optional one-click remediation.
        action: Option<SuggestedAction>,
        /// Stable localization code (for example `nick_in_use`) translated by the UI.
        /// The `title`/`body` fields remain the English fallback.
        notice_code: Option<String>,
    },
    /// Confirmation that a configuration patch was validated, persisted, and applied.
    ConfigUpdated {
        /// Monotonic configuration revision incremented per applied patch.
        revision: u64,
    },
    /// A server profile was created or updated through [`Command::SaveServer`].
    ///
    /// Carries only non-sensitive presentation/editing metadata; passwords and
    /// channel keys are never included.
    ServerProfileUpdated {
        /// Updated or newly created secret-free profile.
        profile: UiServerProfile,
    },
    /// Startup snapshot of non-sensitive appearance settings and configured servers.
    UiConfigSnapshot {
        /// Persisted theme identifier (`dark`, `light`, `slate`, `high-contrast`, `system`).
        theme: String,
        /// UI language code (`pl` or `en`).
        language: String,
        /// Message row density (`cozy`, `compact`, `classic`).
        density: String,
        /// Global UI scale multiplier.
        font_scale: f32,
        /// Configured server profiles with stable session server identifiers.
        servers: Vec<UiServerProfile>,
    },
    /// Startup snapshot of persisted UI session state (layout, last channel, drafts).
    UiStateSnapshot {
        /// Sanitized persisted UI state.
        state: UiStateSnapshot,
    },
    /// Sanitized custom emoji pack snapshot; contains no disk paths or asset bytes.
    CustomEmojiPacksSnapshot {
        /// Maximum 16 packs and 256 entries per pack.
        packs: Vec<CustomEmojiPackSnapshot>,
    },
    /// Secret-free snapshot of the complete persisted configuration for the
    /// settings screen (startup and after each persisted update).
    SettingsSnapshot {
        /// Full secret-free configuration view (boxed to keep `Event` compact).
        settings: Box<UiSettingsView>,
    },
    /// Chunked response to [`Command::RequestRawLog`].
    ///
    /// The JSON codec splits large snapshots into multiple frames carrying the
    /// same `request_id`; only the final frame sets `done: true`.
    RawLogLines {
        /// Correlation ID copied from [`Command::RequestRawLog`].
        request_id: u64,
        /// Matching raw log entries in chronological order.
        entries: Vec<RawLogEntry>,
        /// Whether this is the final chunk of the response.
        done: bool,
    },
}

/// Coalesced batch of events delivered in one UI wake-up (e.g. 16 ms window).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct EventBatch {
    /// Ordered events within this batch.
    pub events: Vec<Event>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_nick_keys_per_casemapping() {
        let rfc = NickKey::normalize("Alice[Bot]", CaseMapping::Rfc1459);
        assert_eq!(rfc.as_str(), "alice{bot}");

        let ascii = NickKey::normalize("Alice[Bot]", CaseMapping::Ascii);
        assert_eq!(ascii.as_str(), "alice[bot]");
    }

    #[test]
    fn chat_message_view_round_trip_preserves_extended_fields() {
        let view = ChatMessageView {
            id: MsgId(42),
            server_msgid: Some("srv-42".to_owned()),
            timestamp_ms: 1_700_000_000_000,
            sender: "Alice".to_owned(),
            sender_key: NickKey::normalize("Alice", CaseMapping::Rfc1459),
            sender_prefix: Some('@'),
            coalesced: true,
            kind: MessageKind::Action,
            system_event: None,
            system_detail: None,
            spans: vec![irc_format::TextSpan {
                kind: irc_format::SpanKind::Text,
                text: "waves".to_owned(),
                style: irc_format::TextStyle::default(),
            }],
            reply_to: Some("parent-1".to_owned()),
            avatar_data_uri: Some("data:image/svg+xml;utf8,<svg/>".to_owned()),
            nick_color_hex: Some("#7AA8FF".to_owned()),
            delivery: Some(DeliveryState::Pending),
        };
        let cloned = view.clone();
        assert_eq!(view, cloned);
        assert_eq!(cloned.kind, MessageKind::Action);
        assert_eq!(cloned.sender_prefix, Some('@'));
        assert_eq!(cloned.nick_color_hex.as_deref(), Some("#7AA8FF"));
    }

    #[test]
    fn config_patch_default_is_valid_and_empty() {
        let patch = ConfigPatch::default();
        assert!(patch.is_empty());
        assert_eq!(patch.validate(), Ok(()));
    }

    #[test]
    fn config_patch_validates_ranges_enums_and_ports() {
        let valid = ConfigPatch {
            general: Some(GeneralPatch {
                language: Some("en".to_owned()),
                ..GeneralPatch::default()
            }),
            appearance: Some(AppearancePatch {
                theme: Some("light".to_owned()),
                font_scale: Some(1.5),
                density: Some("compact".to_owned()),
                ..AppearancePatch::default()
            }),
            messages: Some(MessagesPatch {
                system_events: Some("hidden".to_owned()),
                caps: Some(CapTogglePatch {
                    typing: Some(false),
                    ..CapTogglePatch::default()
                }),
                ..MessagesPatch::default()
            }),
            privacy: Some(PrivacyPatch {
                proxy_enabled: Some(true),
                proxy_kind: Some("socks5".to_owned()),
                proxy_host: Some("127.0.0.1".to_owned()),
                proxy_port: Some(1080),
                ..PrivacyPatch::default()
            }),
            ..ConfigPatch::default()
        };
        assert_eq!(valid.validate(), Ok(()));
        assert!(!valid.is_empty());

        let bad_scale = ConfigPatch {
            appearance: Some(AppearancePatch {
                font_scale: Some(2.5),
                ..AppearancePatch::default()
            }),
            ..ConfigPatch::default()
        };
        assert!(bad_scale.validate().is_err());

        let nan_scale = ConfigPatch {
            appearance: Some(AppearancePatch {
                font_scale: Some(f32::NAN),
                ..AppearancePatch::default()
            }),
            ..ConfigPatch::default()
        };
        assert!(nan_scale.validate().is_err());

        let bad_theme = ConfigPatch {
            appearance: Some(AppearancePatch {
                theme: Some("neon".to_owned()),
                ..AppearancePatch::default()
            }),
            ..ConfigPatch::default()
        };
        assert!(bad_theme.validate().is_err());

        let bad_port = ConfigPatch {
            privacy: Some(PrivacyPatch {
                proxy_port: Some(0),
                ..PrivacyPatch::default()
            }),
            ..ConfigPatch::default()
        };
        assert!(bad_port.validate().is_err());

        let bad_server_port = ConfigPatch {
            servers: vec![ServerPatch {
                id: "libera".to_owned(),
                port: Some(0),
                ..ServerPatch::default()
            }],
            ..ConfigPatch::default()
        };
        assert!(bad_server_port.validate().is_err());
    }

    #[test]
    fn config_patch_debug_redacts_server_secrets() {
        let patch = ConfigPatch {
            servers: vec![ServerPatch {
                id: "libera".to_owned(),
                sasl_password: Some("top-secret-sasl".to_owned()),
                server_password: Some("top-secret-server".to_owned()),
                ..ServerPatch::default()
            }],
            ..ConfigPatch::default()
        };
        let debug = format!("{patch:?}");
        assert!(!debug.contains("top-secret"));
        assert!(debug.contains("[REDACTED]"));
    }

    #[test]
    fn cap_toggles_allow_and_apply_partial_patch() {
        let mut toggles = CapToggles::default();
        assert!(toggles.allows("echo-message"));
        assert!(toggles.allows("something-else"));

        toggles.apply_patch(&CapTogglePatch {
            echo_message: Some(false),
            typing: Some(false),
            ..CapTogglePatch::default()
        });
        assert!(!toggles.allows("echo-message"));
        assert!(!toggles.allows("typing"));
        assert!(toggles.allows("away-notify"));
    }
}
