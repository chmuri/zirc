//! Fast, ReDoS-free local scrollback search using Boyer-Moore-Horspool.
//!
//! Supports case-insensitive ASCII fast-path matching with Unicode lowercase
//! fallback, optional `from:<nick>` sender filtering, and reverse scanning
//! from the newest message with a configurable result limit.

use crate::scrollback::ScrollbackBuffer;
use crate::{ChatMessageView, SearchHit};

/// Parsed search query extracted from raw user input.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedSearchQuery {
    /// Optional sender filter (`from:alice`).
    pub from_nick: Option<String>,
    /// Text needle to search for in message bodies.
    pub needle: String,
}

impl ParsedSearchQuery {
    /// Parses an optional leading/embedded `from:<nick>` filter out of `raw`.
    #[must_use]
    pub fn parse(raw: &str) -> Self {
        let mut from_nick = None;
        let mut needle_parts = Vec::new();

        for token in raw.split_whitespace() {
            if let Some(nick) = token.strip_prefix("from:") {
                if !nick.is_empty() && from_nick.is_none() {
                    from_nick = Some(nick.to_ascii_lowercase());
                    continue;
                }
            }
            needle_parts.push(token);
        }

        Self {
            from_nick,
            needle: needle_parts.join(" "),
        }
    }
}

/// Searches a [`ScrollbackBuffer`] from newest to oldest using Boyer-Moore-Horspool.
///
/// Returns up to `limit` [`SearchHit`] entries with byte offsets into the
/// flattened plain text of each matching message.
#[must_use]
pub fn search_scrollback(
    buffer: &ScrollbackBuffer,
    raw_query: &str,
    limit: usize,
) -> Vec<SearchHit> {
    if limit == 0 {
        return Vec::new();
    }

    let query = ParsedSearchQuery::parse(raw_query);
    if query.needle.is_empty() && query.from_nick.is_none() {
        return Vec::new();
    }

    let is_ascii = query.needle.is_ascii();
    let ascii_needle = if is_ascii {
        query.needle.to_ascii_lowercase().into_bytes()
    } else {
        Vec::new()
    };
    let ascii_table = if is_ascii && !ascii_needle.is_empty() {
        Some(build_bmh_table(&ascii_needle))
    } else {
        None
    };

    let unicode_needle = if !is_ascii {
        query.needle.to_lowercase()
    } else {
        String::new()
    };

    let mut hits = Vec::new();
    let mut scratch = String::new();

    for msg in buffer.iter_rev() {
        if hits.len() >= limit {
            break;
        }

        if let Some(ref sender_filter) = query.from_nick {
            if !msg.sender.eq_ignore_ascii_case(sender_filter) {
                continue;
            }
        }

        if query.needle.is_empty() {
            hits.push(SearchHit {
                msg_id: msg.id,
                match_start: 0,
                match_end: 0,
            });
            continue;
        }

        flatten_message_text(msg, &mut scratch);

        let matched = if let Some(ref table) = ascii_table {
            bmh_find_ascii_ci(scratch.as_bytes(), &ascii_needle, table)
                .map(|start| (start, start + ascii_needle.len()))
        } else {
            find_unicode_ci(&scratch, &unicode_needle)
        };

        if let Some((match_start, match_end)) = matched {
            hits.push(SearchHit {
                msg_id: msg.id,
                match_start,
                match_end,
            });
        }
    }

    hits
}

fn flatten_message_text(msg: &ChatMessageView, out: &mut String) {
    out.clear();
    for span in &msg.spans {
        out.push_str(&span.text);
    }
}

/// Builds the 256-entry bad-character shift table for Boyer-Moore-Horspool.
fn build_bmh_table(needle: &[u8]) -> [usize; 256] {
    let m = needle.len();
    let mut table = [m; 256];
    if m == 0 {
        return table;
    }
    let last = m - 1;
    for (i, &byte) in needle[..last].iter().enumerate() {
        table[usize::from(byte)] = last - i;
    }
    table
}

/// Case-insensitive ASCII Boyer-Moore-Horspool substring search.
///
/// `needle` MUST already be lowercase ASCII and non-empty.
fn bmh_find_ascii_ci(haystack: &[u8], needle: &[u8], table: &[usize; 256]) -> Option<usize> {
    let m = needle.len();
    let n = haystack.len();
    if m == 0 {
        return Some(0);
    }
    if m > n {
        return None;
    }

    let last = m - 1;
    let mut i = 0usize;
    while i + m <= n {
        let mut j = last;
        loop {
            if haystack[i + j].to_ascii_lowercase() != needle[j] {
                break;
            }
            if j == 0 {
                return Some(i);
            }
            j -= 1;
        }
        let skip_byte = haystack[i + last].to_ascii_lowercase();
        i += table[usize::from(skip_byte)];
    }
    None
}

/// Unicode case-insensitive substring search returning byte offsets in the
/// original `haystack`.
///
/// `lower_needle` MUST already be lowercased and non-empty.
fn find_unicode_ci(haystack: &str, lower_needle: &str) -> Option<(usize, usize)> {
    let lower_hay = haystack.to_lowercase();
    let lower_start = lower_hay.find(lower_needle)?;
    let lower_end = lower_start + lower_needle.len();

    // Map byte offsets from `lower_hay` back to `haystack` by char count.
    let start_chars = lower_hay[..lower_start].chars().count();
    let match_chars = lower_hay[lower_start..lower_end].chars().count();

    let mut orig_start = None;
    let mut orig_end = haystack.len();
    for (idx, (byte_pos, _)) in haystack.char_indices().enumerate() {
        if idx == start_chars {
            orig_start = Some(byte_pos);
        }
        if idx == start_chars + match_chars {
            orig_end = byte_pos;
            break;
        }
    }

    orig_start.map(|s| (s, orig_end))
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use super::*;
    use crate::{CaseMapping, MsgId, NickKey};
    use irc_format::{TextSpan, TextStyle};

    fn make_msg(id: u64, sender: &str, text: &str) -> ChatMessageView {
        ChatMessageView {
            id: MsgId(id),
            server_msgid: None,
            timestamp_ms: id * 1000,
            sender: sender.to_string(),
            sender_key: NickKey::normalize(sender, CaseMapping::Rfc1459),
            coalesced: false,
            spans: vec![TextSpan {
                kind: irc_format::SpanKind::Text,
                text: text.to_string(),
                style: TextStyle::default(),
            }],
            reply_to: None,
        }
    }

    #[test]
    fn finds_polish_and_emoji_case_insensitive() {
        let mut buf = ScrollbackBuffer::new(100);
        buf.push_back(make_msg(1, "alice", "Zażółć gęślą jaźń 🚀"));
        buf.push_back(make_msg(2, "bob", "unrelated message"));

        let hits = search_scrollback(&buf, "gęślą", 10);
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].msg_id, MsgId(1));

        let hits_upper = search_scrollback(&buf, "ZAŻÓŁĆ", 10);
        assert_eq!(hits_upper.len(), 1);
        assert_eq!(hits_upper[0].msg_id, MsgId(1));

        let hits_emoji = search_scrollback(&buf, "🚀", 10);
        assert_eq!(hits_emoji.len(), 1);
        assert_eq!(hits_emoji[0].msg_id, MsgId(1));
    }

    #[test]
    fn filters_by_sender_and_scans_newest_first() {
        let mut buf = ScrollbackBuffer::new(100);
        buf.push_back(make_msg(1, "alice", "rust is great"));
        buf.push_back(make_msg(2, "bob", "rust is fast"));
        buf.push_back(make_msg(3, "alice", "rustacean rules"));

        let hits = search_scrollback(&buf, "from:alice rust", 10);
        assert_eq!(hits.len(), 2);
        assert_eq!(hits[0].msg_id, MsgId(3));
        assert_eq!(hits[1].msg_id, MsgId(1));
    }

    #[test]
    fn searches_10k_messages_under_15ms() {
        let mut buf = ScrollbackBuffer::new(10_000);
        for i in 0..10_000u64 {
            let text = if i == 42 {
                "target needle inside a very ordinary chat line"
            } else {
                "just some regular irc channel chatter about daily work"
            };
            buf.push_back(make_msg(i, "user", text));
        }

        let start = Instant::now();
        let hits = search_scrollback(&buf, "target needle", 20);
        let elapsed = start.elapsed();

        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].msg_id, MsgId(42));
        assert!(
            elapsed.as_millis() < 15,
            "search took {elapsed:?}, expected < 15ms"
        );
    }
}
