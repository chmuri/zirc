//! Chunked, bounded scrollback buffer backed by `VecDeque`.
//!
//! Messages are grouped into fixed-capacity chunks (`CHUNK_CAPACITY = 128`) so
//! appending new messages and evicting the oldest chunk stay `O(1)` amortized
//! while keeping lookup and window slicing `O(log N)` via binary search.

use std::collections::{HashSet, VecDeque};

use crate::{ChatMessageView, MsgId};

/// Default number of messages stored per chunk.
pub const CHUNK_CAPACITY: usize = 128;

/// Default maximum number of messages retained in a single channel scrollback.
pub const DEFAULT_MAX_MESSAGES: usize = 10_000;

/// Contiguous chunk of ordered chat messages.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MessageChunk {
    /// Ordered messages from oldest to newest within this chunk.
    pub messages: Vec<ChatMessageView>,
}

impl MessageChunk {
    fn with_capacity() -> Self {
        Self {
            messages: Vec::with_capacity(CHUNK_CAPACITY),
        }
    }

    /// First message in the chunk, if any.
    #[must_use]
    pub fn first(&self) -> Option<&ChatMessageView> {
        self.messages.first()
    }

    /// Last message in the chunk, if any.
    #[must_use]
    pub fn last(&self) -> Option<&ChatMessageView> {
        self.messages.last()
    }
}

/// Result of slicing a virtualized view window out of a [`ScrollbackBuffer`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HistoryWindow {
    /// Messages in chronological order (oldest to newest).
    pub messages: Vec<ChatMessageView>,
    /// True if older messages exist before the first returned message.
    pub has_more_before: bool,
    /// True if newer messages exist after the last returned message.
    pub has_more_after: bool,
}

/// Bounded, chunked scrollback buffer with `O(1)` push/evict and `O(log N)` lookup.
#[derive(Debug, Clone)]
pub struct ScrollbackBuffer {
    chunks: VecDeque<MessageChunk>,
    total_len: usize,
    max_messages: usize,
    known_server_msgids: HashSet<String>,
}

impl Default for ScrollbackBuffer {
    fn default() -> Self {
        Self::new(DEFAULT_MAX_MESSAGES)
    }
}

impl ScrollbackBuffer {
    /// Creates a new scrollback buffer retaining at most `max_messages`.
    ///
    /// A limit of `0` is clamped to `1` so the buffer can always hold at least
    /// the most recent message when pushed.
    #[must_use]
    pub fn new(max_messages: usize) -> Self {
        Self {
            chunks: VecDeque::new(),
            total_len: 0,
            max_messages: max_messages.max(1),
            known_server_msgids: HashSet::new(),
        }
    }

    /// Total number of messages currently stored.
    #[must_use]
    pub fn len(&self) -> usize {
        self.total_len
    }

    /// Returns `true` when the buffer holds no messages.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.total_len == 0
    }

    /// Configured maximum number of messages.
    #[must_use]
    pub fn max_messages(&self) -> usize {
        self.max_messages
    }

    /// Number of allocated chunks.
    #[must_use]
    pub fn chunk_count(&self) -> usize {
        self.chunks.len()
    }

    /// Appends a new message to the back in `O(1)` amortized time, evicting the
    /// oldest chunk when the buffer exceeds `max_messages`.
    ///
    /// Returns `false` if the message had a `server_msgid` already present in
    /// the buffer (deduplicated).
    pub fn push_back(&mut self, msg: ChatMessageView) -> bool {
        if let Some(ref sid) = msg.server_msgid {
            if self.known_server_msgids.contains(sid) {
                return false;
            }
            self.known_server_msgids.insert(sid.clone());
        }

        let need_new_chunk = match self.chunks.back() {
            Some(chunk) => chunk.messages.len() >= CHUNK_CAPACITY,
            None => true,
        };
        if need_new_chunk {
            self.chunks.push_back(MessageChunk::with_capacity());
        }

        if let Some(back) = self.chunks.back_mut() {
            back.messages.push(msg);
            self.total_len += 1;
        }

        self.evict_oldest_chunks();
        true
    }

    /// Prepends older history (e.g. from `CHATHISTORY BEFORE`) while
    /// deduplicating by `server_msgid`.
    ///
    /// `history` should be ordered from oldest to newest. Returns the number
    /// of newly inserted messages.
    pub fn prepend_history(&mut self, history: Vec<ChatMessageView>) -> usize {
        let mut fresh = Vec::with_capacity(history.len());
        for msg in history {
            if let Some(ref sid) = msg.server_msgid {
                if !self.known_server_msgids.insert(sid.clone()) {
                    continue;
                }
            }
            fresh.push(msg);
        }

        if fresh.is_empty() {
            return 0;
        }

        let inserted = fresh.len();
        let mut new_chunks: Vec<MessageChunk> =
            Vec::with_capacity(inserted.div_ceil(CHUNK_CAPACITY));

        let mut iter = fresh.into_iter();
        loop {
            let mut chunk = MessageChunk::with_capacity();
            for _ in 0..CHUNK_CAPACITY {
                match iter.next() {
                    Some(msg) => chunk.messages.push(msg),
                    None => break,
                }
            }
            if chunk.messages.is_empty() {
                break;
            }
            new_chunks.push(chunk);
        }

        // Push in reverse order so the oldest chunk ends up at the front.
        for chunk in new_chunks.into_iter().rev() {
            self.total_len += chunk.messages.len();
            self.chunks.push_front(chunk);
        }

        self.evict_oldest_chunks();
        inserted
    }

    /// Evicts whole oldest chunks when `total_len` exceeds `max_messages`.
    fn evict_oldest_chunks(&mut self) {
        while self.total_len > self.max_messages {
            let Some(front_len) = self.chunks.front().map(|c| c.messages.len()) else {
                break;
            };
            // Always evict whole chunks to stay O(1); if removing the front
            // chunk would leave the buffer empty, stop.
            if self.chunks.len() <= 1 || self.total_len.saturating_sub(front_len) == 0 {
                break;
            }
            if let Some(evicted) = self.chunks.pop_front() {
                self.total_len = self.total_len.saturating_sub(evicted.messages.len());
                for msg in evicted.messages {
                    if let Some(sid) = msg.server_msgid {
                        self.known_server_msgids.remove(&sid);
                    }
                }
            }
        }
    }

    /// Returns a reference to the message at logical index `idx` (`0` = oldest).
    #[must_use]
    pub fn get(&self, idx: usize) -> Option<&ChatMessageView> {
        let mut remaining = idx;
        for chunk in &self.chunks {
            if remaining < chunk.messages.len() {
                return chunk.messages.get(remaining);
            }
            remaining -= chunk.messages.len();
        }
        None
    }

    /// Finds the chunk and intra-chunk index of `target` using binary search (`O(log N)`).
    #[must_use]
    pub fn find_by_id(&self, target: MsgId) -> Option<(usize, usize)> {
        if self.chunks.is_empty() {
            return None;
        }
        let chunk_idx = self
            .chunks
            .partition_point(|chunk| chunk.last().map(|m| m.id < target).unwrap_or(false));
        let chunk = self.chunks.get(chunk_idx)?;
        let msg_idx = chunk.messages.partition_point(|m| m.id < target);
        let msg = chunk.messages.get(msg_idx)?;
        if msg.id == target {
            Some((chunk_idx, msg_idx))
        } else {
            None
        }
    }

    /// Finds the logical message reference matching `target` via binary search.
    #[must_use]
    pub fn get_by_id(&self, target: MsgId) -> Option<&ChatMessageView> {
        let (ci, mi) = self.find_by_id(target)?;
        self.chunks.get(ci)?.messages.get(mi)
    }

    /// Finds the first message with `timestamp_ms >= target_ts` using binary search (`O(log N)`).
    #[must_use]
    pub fn find_by_timestamp(&self, target_ts: u64) -> Option<(usize, usize)> {
        if self.chunks.is_empty() {
            return None;
        }
        let chunk_idx = self.chunks.partition_point(|chunk| {
            chunk
                .last()
                .map(|m| m.timestamp_ms < target_ts)
                .unwrap_or(false)
        });
        let chunk = self.chunks.get(chunk_idx)?;
        let msg_idx = chunk
            .messages
            .partition_point(|m| m.timestamp_ms < target_ts);
        if msg_idx < chunk.messages.len() {
            Some((chunk_idx, msg_idx))
        } else {
            None
        }
    }

    /// Finds a message by its IRCv3 `server_msgid` (used for `+draft/reply` jumps).
    #[must_use]
    pub fn find_by_server_msgid(&self, server_msgid: &str) -> Option<&ChatMessageView> {
        if !self.known_server_msgids.contains(server_msgid) {
            return None;
        }
        for chunk in self.chunks.iter().rev() {
            for msg in chunk.messages.iter().rev() {
                if msg.server_msgid.as_deref() == Some(server_msgid) {
                    return Some(msg);
                }
            }
        }
        None
    }

    /// Returns a virtualized window of up to `before + 1 + after` messages centered on `anchor`.
    ///
    /// If `anchor` is not found, returns an empty [`HistoryWindow`].
    #[must_use]
    pub fn window_around(&self, anchor: MsgId, before: usize, after: usize) -> HistoryWindow {
        let Some((chunk_idx, msg_idx)) = self.find_by_id(anchor) else {
            return HistoryWindow {
                messages: Vec::new(),
                has_more_before: false,
                has_more_after: false,
            };
        };

        let linear = self.to_linear_index(chunk_idx, msg_idx);
        let start = linear.saturating_sub(before);
        let end = linear
            .saturating_add(after)
            .saturating_add(1)
            .min(self.total_len);

        let messages = self.slice_range(start, end);
        HistoryWindow {
            messages,
            has_more_before: start > 0,
            has_more_after: end < self.total_len,
        }
    }

    /// Returns the most recent `limit` messages in chronological order.
    #[must_use]
    pub fn latest_window(&self, limit: usize) -> HistoryWindow {
        let start = self.total_len.saturating_sub(limit);
        let messages = self.slice_range(start, self.total_len);
        HistoryWindow {
            messages,
            has_more_before: start > 0,
            has_more_after: false,
        }
    }

    /// Iterates over all messages from newest to oldest.
    pub fn iter_rev(&self) -> impl Iterator<Item = &ChatMessageView> {
        self.chunks
            .iter()
            .rev()
            .flat_map(|chunk| chunk.messages.iter().rev())
    }

    /// Iterates over all messages from oldest to newest.
    pub fn iter(&self) -> impl Iterator<Item = &ChatMessageView> {
        self.chunks.iter().flat_map(|chunk| chunk.messages.iter())
    }

    fn to_linear_index(&self, chunk_idx: usize, msg_idx: usize) -> usize {
        let mut linear = msg_idx;
        for i in 0..chunk_idx {
            if let Some(chunk) = self.chunks.get(i) {
                linear += chunk.messages.len();
            }
        }
        linear
    }

    fn slice_range(&self, start: usize, end: usize) -> Vec<ChatMessageView> {
        if start >= end || self.chunks.is_empty() {
            return Vec::new();
        }
        let mut out = Vec::with_capacity(end - start);
        let mut pos = 0usize;
        for chunk in &self.chunks {
            let chunk_end = pos + chunk.messages.len();
            if chunk_end <= start {
                pos = chunk_end;
                continue;
            }
            if pos >= end {
                break;
            }
            let local_start = start.saturating_sub(pos);
            let local_end = (end - pos).min(chunk.messages.len());
            for msg in &chunk.messages[local_start..local_end] {
                out.push(msg.clone());
            }
            pos = chunk_end;
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{CaseMapping, NickKey};
    use irc_format::{TextSpan, TextStyle};

    fn make_msg(
        id: u64,
        ts: u64,
        sender: &str,
        text: &str,
        server_msgid: Option<&str>,
    ) -> ChatMessageView {
        ChatMessageView {
            id: MsgId(id),
            server_msgid: server_msgid.map(str::to_string),
            timestamp_ms: ts,
            sender: sender.to_string(),
            sender_key: NickKey::normalize(sender, CaseMapping::Rfc1459),
            sender_prefix: None,
            coalesced: false,
            kind: crate::coalesce::MessageKind::Chat,
            system_event: None,
            system_detail: None,
            spans: vec![TextSpan {
                kind: irc_format::SpanKind::Text,
                text: text.to_string(),
                style: TextStyle::default(),
            }],
            reply_to: None,
            avatar_data_uri: None,
            nick_color_hex: None,
            delivery: None,
        }
    }

    #[test]
    fn evicts_oldest_chunks_beyond_limit() {
        let mut buf = ScrollbackBuffer::new(10_000);
        for i in 0..10_500u64 {
            let sid = format!("m-{i}");
            buf.push_back(make_msg(i, i * 1000, "alice", "hello", Some(&sid)));
        }
        assert!(buf.len() <= 10_000);
        assert!(buf.len() > 10_000 - CHUNK_CAPACITY);
        assert!(buf.get_by_id(MsgId(0)).is_none());
        assert!(buf.get_by_id(MsgId(10_499)).is_some());
    }

    #[test]
    fn prepend_history_deduplicates_by_server_msgid() {
        let mut buf = ScrollbackBuffer::new(1_000);
        buf.push_back(make_msg(10, 10_000, "alice", "ten", Some("s10")));
        buf.push_back(make_msg(11, 11_000, "bob", "eleven", Some("s11")));

        let history = vec![
            make_msg(8, 8_000, "alice", "eight", Some("s8")),
            make_msg(9, 9_000, "bob", "nine", Some("s9")),
            make_msg(10, 10_000, "alice", "dup-ten", Some("s10")),
        ];
        let inserted = buf.prepend_history(history);
        assert_eq!(inserted, 2);
        assert_eq!(buf.len(), 4);
        assert_eq!(buf.get(0).map(|m| m.id), Some(MsgId(8)));
        assert_eq!(buf.get(2).map(|m| m.id), Some(MsgId(10)));
    }

    #[test]
    fn binary_search_by_id_and_timestamp() {
        let mut buf = ScrollbackBuffer::new(2_000);
        for i in 0..500u64 {
            buf.push_back(make_msg(i * 2, i * 100, "alice", "msg", None));
        }
        assert_eq!(buf.get_by_id(MsgId(256)).map(|m| m.id), Some(MsgId(256)));
        assert!(buf.get_by_id(MsgId(257)).is_none());

        let (ci, mi) = match buf.find_by_timestamp(25_050) {
            Some(pos) => pos,
            None => panic!("expected timestamp match"),
        };
        let found = &buf.chunks[ci].messages[mi];
        assert_eq!(found.timestamp_ms, 25_100);
    }

    #[test]
    fn window_around_returns_correct_slice_and_flags() {
        let mut buf = ScrollbackBuffer::new(1_000);
        for i in 0..300u64 {
            buf.push_back(make_msg(i, i * 10, "alice", "hi", None));
        }
        let win = buf.window_around(MsgId(150), 2, 3);
        assert_eq!(win.messages.len(), 6);
        assert_eq!(win.messages.first().map(|m| m.id), Some(MsgId(148)));
        assert_eq!(win.messages.last().map(|m| m.id), Some(MsgId(153)));
        assert!(win.has_more_before);
        assert!(win.has_more_after);

        let edge = buf.window_around(MsgId(0), 5, 2);
        assert_eq!(edge.messages.len(), 3);
        assert!(!edge.has_more_before);
        assert!(edge.has_more_after);
    }
}
