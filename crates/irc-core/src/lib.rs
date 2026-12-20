//! Pure, deterministic IRC client domain model, state machines, scrollback,
//! search/fuzzy engines, and the typed `Command`/`Event` contract.
//!
//! This crate performs zero network or filesystem I/O and has zero external dependencies.

#![forbid(unsafe_code)]

pub mod autocomplete;
pub mod coalesce;
pub mod command;
pub mod fuzzy;
pub mod human_errors;
pub mod scrollback;
pub mod search;
pub mod state;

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
    /// True when this message continues the preceding sender group.
    pub coalesced: bool,
    /// Formatted semantic text spans.
    pub spans: Vec<TextSpan>,
    /// Optional target `msgid` for `+draft/reply`.
    pub reply_to: Option<String>,
}

/// Single search hit in a channel's local scrollback.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SearchHit {
    /// Matched message identifier.
    pub msg_id: MsgId,
    /// Byte start offset within the plain message text.
    pub match_start: usize,
    /// Byte end offset within the plain message text.
    pub match_end: usize,
}

/// Ranked entry returned for the `Ctrl+K` fuzzy quick-switcher.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QuickSwitchItem {
    /// Owning server.
    pub server_id: ServerId,
    /// Target channel or DM.
    pub channel_id: ChannelId,
    /// Displayed label.
    pub label: String,
    /// Relevance score (higher is better).
    pub score: i32,
}

/// Strongly typed commands sent from `irc-ui` to the engine coordinator.
#[derive(Debug, Clone, PartialEq, Eq)]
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
    /// Search local channel history.
    SearchChannel {
        /// Correlation ID for matching UI responses.
        request_id: u64,
        /// Target server.
        server_id: ServerId,
        /// Target channel.
        channel_id: ChannelId,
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
    /// Switch active channel focus.
    SetActiveChannel {
        /// Target server.
        server_id: ServerId,
        /// Target channel.
        channel_id: ChannelId,
    },
    /// Request graceful shutdown of all network and logging threads.
    Shutdown,
}

/// Strongly typed events emitted by the engine to `irc-ui`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Event {
    /// Server connection state transitioned.
    ServerStateChanged {
        /// Server identifier.
        server_id: ServerId,
        /// New state.
        state: ConnectionState,
    },
    /// Full or updated channel summary list for a server.
    ChannelListUpdated {
        /// Server identifier.
        server_id: ServerId,
        /// Ordered channels and DMs.
        channels: Vec<ChannelSummary>,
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
    /// Response to [`Command::RequestHistoryWindow`].
    HistoryWindowLoaded {
        /// Server identifier.
        server_id: ServerId,
        /// Channel identifier.
        channel_id: ChannelId,
        /// Windowed messages.
        messages: Vec<ChatMessageView>,
        /// Whether older history exists locally or remotely.
        has_more_before: bool,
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
    },
}

/// Coalesced batch of events delivered in one UI wake-up (e.g. 16 ms window).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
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
}
