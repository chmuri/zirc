//! Pure, deterministic state machines for IRC networks, channels, users,
//! `ISUPPORT (005)` parameters, and IRCv3 extensions.

use std::collections::{BTreeMap, BTreeSet, VecDeque};

use crate::{CaseMapping, ChannelId, ConnectionState, MsgId, NickKey, ServerId, TypingState};

/// Time-to-live for IRCv3 `+typing` indicators (6 seconds).
pub const TYPING_TTL_MS: u64 = 6_000;

/// Maximum number of pending `echo-message` deduplication entries per network.
pub const MAX_PENDING_ECHOES: usize = 256;

/// Parsed `ISUPPORT (005)` capabilities relevant to client state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ISupport {
    /// Active nickname/channel case-folding rule.
    pub casemapping: CaseMapping,
    /// Ordered mode letters mapped to prefix characters (e.g. `('o', '@')`, `('v', '+')`).
    pub prefixes: Vec<(char, char)>,
    /// Allowed channel prefix characters (default `['#', '&']`).
    pub chantypes: Vec<char>,
    /// Maximum IRC line length in bytes (default `512`).
    pub linelen: usize,
    /// Supported `STATUSMSG` prefixes (e.g. `['@', '+']`).
    pub statusmsg: Vec<char>,
}

impl Default for ISupport {
    fn default() -> Self {
        Self {
            casemapping: CaseMapping::Rfc1459,
            prefixes: vec![('o', '@'), ('h', '%'), ('v', '+')],
            chantypes: vec!['#', '&'],
            linelen: 512,
            statusmsg: Vec::new(),
        }
    }
}

impl ISupport {
    /// Applies a single `ISUPPORT (005)` token such as `CASEMAPPING=ascii` or `PREFIX=(ov)@+`.
    pub fn apply_token(&mut self, token: &str) {
        let Some((key, value)) = token.split_once('=') else {
            return;
        };
        match key {
            "CASEMAPPING" => {
                self.casemapping = match value {
                    "ascii" => CaseMapping::Ascii,
                    _ => CaseMapping::Rfc1459,
                };
            }
            "PREFIX" => {
                if let Some((modes, chars)) =
                    value.strip_prefix('(').and_then(|s| s.split_once(')'))
                {
                    let parsed: Vec<(char, char)> = modes.chars().zip(chars.chars()).collect();
                    if !parsed.is_empty() {
                        self.prefixes = parsed;
                    }
                }
            }
            "CHANTYPES" => {
                if !value.is_empty() {
                    self.chantypes = value.chars().collect();
                }
            }
            "LINELEN" => {
                if let Ok(len) = value.parse::<usize>() {
                    if len >= 512 {
                        self.linelen = len;
                    }
                }
            }
            "STATUSMSG" => {
                self.statusmsg = value.chars().collect();
            }
            _ => {}
        }
    }

    /// Returns the highest prefix character for a set of user channel modes.
    #[must_use]
    pub fn highest_prefix(&self, modes: &BTreeSet<char>) -> Option<char> {
        self.prefixes
            .iter()
            .find(|(mode, _)| modes.contains(mode))
            .map(|(_, prefix)| *prefix)
    }
}

/// State of a single user inside a channel.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChannelMember {
    /// Canonical normalized nick key.
    pub key: NickKey,
    /// Display nickname preserving server casing.
    pub nick: String,
    /// Active channel mode letters (e.g. `o`, `h`, `v`).
    pub modes: BTreeSet<char>,
    /// True when the user is marked away (`away-notify`).
    pub is_away: bool,
    /// Optional IRCv3 account name (`account-notify` / `extended-join`).
    pub account: Option<String>,
}

/// State of a single joined or parted channel.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChannelState {
    /// Channel identifier.
    pub id: ChannelId,
    /// Display name (e.g. `#rust-pl`).
    pub name: String,
    /// Whether the client is currently joined.
    pub joined: bool,
    /// Channel topic text, if any.
    pub topic: Option<String>,
    /// Optional nickname of who set the topic.
    pub topic_set_by: Option<String>,
    /// Active channel mode flags.
    pub modes: BTreeSet<char>,
    /// Members keyed by normalized [`NickKey`].
    pub members: BTreeMap<NickKey, ChannelMember>,
    /// Unread message count since last read marker.
    pub unread_count: u32,
    /// Unread mention count.
    pub mention_count: u32,
    /// Highest message ID marked as read.
    pub read_marker: Option<MsgId>,
    /// Active `+typing` indicators mapped from [`NickKey`] to `(nick, expires_at_ms)`.
    pub typing: BTreeMap<NickKey, (String, u64)>,
    /// `+draft/react` reactions: `target_msgid -> emoji -> set of reactor NickKeys`.
    pub reactions: BTreeMap<String, BTreeMap<String, BTreeSet<NickKey>>>,
    /// `+draft/reply` thread index: `parent_msgid -> child msgids`.
    pub replies: BTreeMap<String, Vec<String>>,
}

impl ChannelState {
    /// Creates a new channel state.
    #[must_use]
    pub fn new(id: ChannelId, name: String) -> Self {
        Self {
            id,
            name,
            joined: false,
            topic: None,
            topic_set_by: None,
            modes: BTreeSet::new(),
            members: BTreeMap::new(),
            unread_count: 0,
            mention_count: 0,
            read_marker: None,
            typing: BTreeMap::new(),
            reactions: BTreeMap::new(),
            replies: BTreeMap::new(),
        }
    }

    /// Updates a user's `+typing` state with a 6-second expiration.
    pub fn update_typing(&mut self, key: NickKey, nick: String, state: TypingState, now_ms: u64) {
        match state {
            TypingState::Active | TypingState::Paused => {
                self.typing
                    .insert(key, (nick, now_ms.saturating_add(TYPING_TTL_MS)));
            }
            TypingState::Done => {
                self.typing.remove(&key);
            }
        }
    }

    /// Expires stale `+typing` indicators and returns currently active nicknames.
    pub fn expire_and_list_typers(&mut self, now_ms: u64) -> Vec<String> {
        self.typing
            .retain(|_, (_, expires_at)| *expires_at > now_ms);
        self.typing.values().map(|(nick, _)| nick.clone()).collect()
    }

    /// Toggles an IRCv3 `+draft/react` reaction for `reactor`.
    ///
    /// Returns `(total_count, reacted_by_local)` for the updated emoji.
    pub fn toggle_reaction(
        &mut self,
        target_msgid: &str,
        emoji: &str,
        reactor: NickKey,
        local_key: &NickKey,
    ) -> (u32, bool) {
        let by_emoji = self.reactions.entry(target_msgid.to_string()).or_default();
        let reactors = by_emoji.entry(emoji.to_string()).or_default();
        if !reactors.insert(reactor.clone()) {
            reactors.remove(&reactor);
        }
        let count = u32::try_from(reactors.len()).unwrap_or(u32::MAX);
        let reacted_by_me = reactors.contains(local_key);
        if reactors.is_empty() {
            by_emoji.remove(emoji);
        }
        if by_emoji.is_empty() {
            self.reactions.remove(target_msgid);
        }
        (count, reacted_by_me)
    }

    /// Records an IRCv3 `+draft/reply` link from `child_msgid` to `parent_msgid`.
    pub fn record_reply(&mut self, parent_msgid: &str, child_msgid: &str) {
        self.replies
            .entry(parent_msgid.to_string())
            .or_default()
            .push(child_msgid.to_string());
    }

    /// Advances the read marker and clears unread/mention counters.
    pub fn mark_read(&mut self, up_to: MsgId) {
        if self.read_marker.is_none_or(|current| up_to >= current) {
            self.read_marker = Some(up_to);
            self.unread_count = 0;
            self.mention_count = 0;
        }
    }
}

/// Top-level state machine for a single IRC network connection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NetworkState {
    /// Network identifier.
    pub server_id: ServerId,
    /// Current connection state.
    pub connection: ConnectionState,
    /// Parsed `ISUPPORT (005)` parameters.
    pub isupport: ISupport,
    /// Joined and known channels keyed by [`ChannelId`].
    pub channels: BTreeMap<ChannelId, ChannelState>,
    /// Bounded queue of outgoing `(target, text)` entries awaiting `echo-message`.
    pending_echoes: VecDeque<(String, String)>,
    /// Active IRCv3 `batch` / `chathistory` identifiers mapped to batch type.
    pub active_batches: BTreeMap<String, String>,
}

impl NetworkState {
    /// Creates a new disconnected network state.
    #[must_use]
    pub fn new(server_id: ServerId) -> Self {
        Self {
            server_id,
            connection: ConnectionState::Disconnected { reason: None },
            isupport: ISupport::default(),
            channels: BTreeMap::new(),
            pending_echoes: VecDeque::new(),
            active_batches: BTreeMap::new(),
        }
    }

    /// Records a locally sent message for `echo-message` deduplication.
    pub fn record_pending_echo(&mut self, target: String, text: String) {
        if self.pending_echoes.len() >= MAX_PENDING_ECHOES {
            self.pending_echoes.pop_front();
        }
        self.pending_echoes.push_back((target, text));
    }

    /// Returns `true` if the incoming echoed message matches a pending local send
    /// (and consumes the matching pending entry).
    pub fn consume_matching_echo(&mut self, target: &str, text: &str) -> bool {
        if let Some(pos) = self
            .pending_echoes
            .iter()
            .position(|(t, body)| t == target && body == text)
        {
            self.pending_echoes.remove(pos);
            true
        } else {
            false
        }
    }

    /// Starts tracking an IRCv3 `BATCH +ref type`.
    pub fn start_batch(&mut self, reference: String, batch_type: String) {
        self.active_batches.insert(reference, batch_type);
    }

    /// Ends tracking an IRCv3 `BATCH -ref`.
    pub fn end_batch(&mut self, reference: &str) -> Option<String> {
        self.active_batches.remove(reference)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn isupport_parses_casemapping_and_prefix() {
        let mut isupport = ISupport::default();
        isupport.apply_token("CASEMAPPING=ascii");
        isupport.apply_token("PREFIX=(qaohv)~&@%+");
        isupport.apply_token("CHANTYPES=#");
        isupport.apply_token("LINELEN=1024");
        isupport.apply_token("STATUSMSG=@+");

        assert_eq!(isupport.casemapping, CaseMapping::Ascii);
        assert_eq!(isupport.linelen, 1024);
        assert_eq!(isupport.chantypes, vec!['#']);
        assert_eq!(isupport.statusmsg, vec!['@', '+']);

        let mut modes = BTreeSet::new();
        modes.insert('v');
        modes.insert('o');
        assert_eq!(isupport.highest_prefix(&modes), Some('@'));
    }

    #[test]
    fn typing_expires_after_ttl() {
        let mut ch = ChannelState::new(ChannelId(1), "#rust".to_string());
        let alice = NickKey::normalize("Alice", CaseMapping::Rfc1459);
        ch.update_typing(alice, "Alice".to_string(), TypingState::Active, 1_000);
        assert_eq!(ch.expire_and_list_typers(5_000), vec!["Alice"]);
        assert!(ch.expire_and_list_typers(7_000).is_empty());
    }

    #[test]
    fn toggles_reactions_and_tracks_replies() {
        let mut ch = ChannelState::new(ChannelId(1), "#rust".to_string());
        let me = NickKey::normalize("me", CaseMapping::Rfc1459);
        let bob = NickKey::normalize("bob", CaseMapping::Rfc1459);

        assert_eq!(ch.toggle_reaction("m1", "👍", me.clone(), &me), (1, true));
        assert_eq!(ch.toggle_reaction("m1", "👍", bob, &me), (2, true));
        assert_eq!(ch.toggle_reaction("m1", "👍", me.clone(), &me), (1, false));

        ch.record_reply("m1", "m2");
        assert_eq!(ch.replies.get("m1"), Some(&vec!["m2".to_string()]));
    }

    #[test]
    fn deduplicates_echo_message_and_tracks_batches() {
        let mut net = NetworkState::new(ServerId(1));
        net.record_pending_echo("#rust".to_string(), "hi".to_string());
        assert!(net.consume_matching_echo("#rust", "hi"));
        assert!(!net.consume_matching_echo("#rust", "hi"));

        net.start_batch("b1".to_string(), "chathistory".to_string());
        assert_eq!(net.end_batch("b1"), Some("chathistory".to_string()));
        assert_eq!(net.end_batch("b1"), None);
    }
}
