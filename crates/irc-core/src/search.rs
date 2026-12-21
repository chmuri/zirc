//! Fast, ReDoS-free local scrollback search using Boyer-Moore-Horspool.
//!
//! Supports case-insensitive ASCII fast-path matching with Unicode lowercase
//! fallback, optional `from:<nick>` sender filtering, and reverse scanning
//! from the newest message with a configurable result limit.

use crate::scrollback::ScrollbackBuffer;
use crate::{ChatMessageView, SearchHit};

/// Maximum UTF-8 byte length of a [`SearchHit::snippet`].
pub const MAX_SNIPPET_BYTES: usize = 120;

/// Parsed search query extracted from raw user input.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedSearchQuery {
    /// Optional sender filter (`from:alice`).
    pub from_nick: Option<String>,
    /// Optional exclusive upper-bound UTC timestamp in ms (`before:YYYY-MM-DD`).
    pub before_ts: Option<u64>,
    /// Optional inclusive lower-bound UTC timestamp in ms (`after:YYYY-MM-DD`).
    pub after_ts: Option<u64>,
    /// Whether `needle` contains `*` or `?` wildcard characters.
    pub wildcard: bool,
    /// Invalid `before:`/`after:` date tokens encountered during parsing.
    pub invalid_dates: Vec<String>,
    /// Text needle to search for in message bodies.
    pub needle: String,
}

impl ParsedSearchQuery {
    /// Parses optional `from:<nick>`, `before:YYYY-MM-DD`, and `after:YYYY-MM-DD`
    /// filters out of `raw`.
    #[must_use]
    pub fn parse(raw: &str) -> Self {
        let mut from_nick = None;
        let mut before_ts = None;
        let mut after_ts = None;
        let mut invalid_dates = Vec::new();
        let mut needle_parts = Vec::new();

        for token in raw.split_whitespace() {
            if let Some(nick) = token.strip_prefix("from:") {
                if !nick.is_empty() && from_nick.is_none() {
                    from_nick = Some(nick.to_ascii_lowercase());
                    continue;
                }
            } else if let Some(date_str) = token.strip_prefix("before:") {
                if !date_str.is_empty() {
                    match parse_iso_date_utc_ms(date_str) {
                        Some(ts) => {
                            if before_ts.is_none() {
                                before_ts = Some(ts);
                            }
                        }
                        None => invalid_dates.push(token.to_owned()),
                    }
                    continue;
                }
            } else if let Some(date_str) = token.strip_prefix("after:") {
                if !date_str.is_empty() {
                    match parse_iso_date_utc_ms(date_str) {
                        Some(ts) => {
                            if after_ts.is_none() {
                                after_ts = Some(ts);
                            }
                        }
                        None => invalid_dates.push(token.to_owned()),
                    }
                    continue;
                }
            }
            needle_parts.push(token);
        }

        let needle = needle_parts.join(" ");
        let wildcard = needle.contains('*') || needle.contains('?');

        Self {
            from_nick,
            before_ts,
            after_ts,
            wildcard,
            invalid_dates,
            needle,
        }
    }
}

/// Parses an ISO 8601 calendar date (`YYYY-MM-DD`) into UTC midnight Unix milliseconds.
#[must_use]
pub fn parse_iso_date_utc_ms(input: &str) -> Option<u64> {
    let bytes = input.as_bytes();
    if bytes.len() != 10 || bytes[4] != b'-' || bytes[7] != b'-' {
        return None;
    }
    let year: i64 = input[0..4].parse().ok()?;
    let month: u32 = input[5..7].parse().ok()?;
    let day: u32 = input[8..10].parse().ok()?;

    if !(1970..=9999).contains(&year) || !(1..=12).contains(&month) {
        return None;
    }
    let max_day = days_in_month(year, month);
    if day == 0 || day > max_day {
        return None;
    }

    let days = days_from_civil(year, month, day);
    if days < 0 {
        return None;
    }
    (days as u64).checked_mul(86_400_000)
}

fn is_leap_year(year: i64) -> bool {
    (year % 4 == 0 && year % 100 != 0) || (year % 400 == 0)
}

fn days_in_month(year: i64, month: u32) -> u32 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => {
            if is_leap_year(year) {
                29
            } else {
                28
            }
        }
        _ => 0,
    }
}

/// Howard Hinnant's civil-to-days conversion (days since 1970-01-01).
fn days_from_civil(year: i64, month: u32, day: u32) -> i64 {
    let y = year - i64::from(month <= 2);
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = (y - era * 400) as u64;
    let m = u64::from(month);
    let d = u64::from(day);
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe as i64 - 719_468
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
    if query.needle.is_empty()
        && query.from_nick.is_none()
        && query.before_ts.is_none()
        && query.after_ts.is_none()
    {
        return Vec::new();
    }

    let is_ascii = query.needle.is_ascii();
    let ascii_needle = if is_ascii && !query.wildcard {
        query.needle.to_ascii_lowercase().into_bytes()
    } else {
        Vec::new()
    };
    let ascii_table = if is_ascii && !query.wildcard && !ascii_needle.is_empty() {
        Some(build_bmh_table(&ascii_needle))
    } else {
        None
    };

    let unicode_needle = if !is_ascii && !query.wildcard {
        query.needle.to_lowercase()
    } else {
        String::new()
    };

    let wildcard_pattern = if query.wildcard {
        collapse_wildcards(&query.needle.to_lowercase())
    } else {
        Vec::new()
    };

    let mut hits = Vec::new();
    let mut scratch = String::new();

    for msg in buffer.iter_rev() {
        if hits.len() >= limit {
            break;
        }

        if let Some(after) = query.after_ts {
            if msg.timestamp_ms < after {
                continue;
            }
        }
        if let Some(before) = query.before_ts {
            if msg.timestamp_ms >= before {
                continue;
            }
        }

        if let Some(ref sender_filter) = query.from_nick {
            if !msg.sender.eq_ignore_ascii_case(sender_filter) {
                continue;
            }
        }

        flatten_message_text(msg, &mut scratch);

        if query.needle.is_empty() {
            let (snippet, _) = build_snippet(&scratch, 0, 0);
            hits.push(SearchHit {
                msg_id: msg.id,
                match_start: 0,
                match_end: 0,
                snippet_match_start: 0,
                snippet_match_end: 0,
                snippet,
                sender: msg.sender.clone(),
                timestamp_ms: msg.timestamp_ms,
                server_id: None,
                channel_id: None,
                channel_name: None,
            });
            continue;
        }

        let matched = if query.wildcard {
            wildcard_find_ci(&scratch, &wildcard_pattern)
        } else if let Some(ref table) = ascii_table {
            bmh_find_ascii_ci(scratch.as_bytes(), &ascii_needle, table)
                .map(|start| (start, start + ascii_needle.len()))
        } else {
            find_unicode_ci(&scratch, &unicode_needle)
        };

        if let Some((match_start, match_end)) = matched {
            let (snippet, snippet_offset) = build_snippet(&scratch, match_start, match_end);
            let snippet_match_start = match_start
                .saturating_sub(snippet_offset)
                .min(snippet.len());
            let snippet_match_end = match_end
                .saturating_sub(snippet_offset)
                .min(snippet.len())
                .max(snippet_match_start);
            hits.push(SearchHit {
                msg_id: msg.id,
                match_start,
                match_end,
                snippet_match_start,
                snippet_match_end,
                snippet,
                sender: msg.sender.clone(),
                timestamp_ms: msg.timestamp_ms,
                server_id: None,
                channel_id: None,
                channel_name: None,
            });
        }
    }

    hits
}

/// Builds a UTF-8-safe snippet of at most [`MAX_SNIPPET_BYTES`] bytes centered
/// around `match_start..match_end` in `text`.
///
/// Returns the snippet together with the byte offset in `text` where the
/// snippet starts, so callers can translate full-text match offsets into
/// snippet-relative offsets.
fn build_snippet(text: &str, match_start: usize, match_end: usize) -> (String, usize) {
    if text.len() <= MAX_SNIPPET_BYTES {
        return (text.to_owned(), 0);
    }

    let mut start = match_start.min(text.len()).saturating_sub(30);
    while start > 0 && !text.is_char_boundary(start) {
        start -= 1;
    }

    let mut end = (start + MAX_SNIPPET_BYTES).min(text.len());
    if match_end > end && match_end <= start + MAX_SNIPPET_BYTES {
        end = match_end.min(text.len());
    }
    while end > start && !text.is_char_boundary(end) {
        end -= 1;
    }

    (text[start..end].to_owned(), start)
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

/// Collapses consecutive `*` wildcards into a single `*` so patterns like
/// `"*****"` behave identically to `"*"`.
fn collapse_wildcards(lower_pattern: &str) -> Vec<char> {
    let mut out = Vec::with_capacity(lower_pattern.len());
    let mut prev_star = false;
    for ch in lower_pattern.chars() {
        if ch == '*' {
            if !prev_star {
                out.push('*');
                prev_star = true;
            }
        } else {
            out.push(ch);
            prev_star = false;
        }
    }
    out
}

/// ReDoS-free case-insensitive wildcard substring search supporting `*` and `?`.
///
/// Uses an iterative two-pointer algorithm without recursion or exponential
/// backtracking. Returns byte offsets `(match_start, match_end)` in `haystack`.
fn wildcard_find_ci(haystack: &str, pattern: &[char]) -> Option<(usize, usize)> {
    if pattern.is_empty() {
        return Some((0, 0));
    }

    let chars: Vec<(usize, char)> = haystack
        .char_indices()
        .map(|(byte_pos, ch)| (byte_pos, ch.to_lowercase().next().unwrap_or(ch)))
        .collect();
    let n = chars.len();
    let max_start = if pattern[0] == '*' { 0 } else { n };

    for start_idx in 0..=max_start {
        if let Some(end_idx) = wildcard_match_prefix(&chars, start_idx, pattern) {
            let start_byte = if start_idx < n {
                chars[start_idx].0
            } else {
                haystack.len()
            };
            let end_byte = if end_idx < n {
                chars[end_idx].0
            } else {
                haystack.len()
            };
            return Some((start_byte, end_byte));
        }
    }
    None
}

/// Attempts to match `pattern` against `chars[start_idx..]` returning the
/// exclusive char index where the match ended.
fn wildcard_match_prefix(
    chars: &[(usize, char)],
    start_idx: usize,
    pattern: &[char],
) -> Option<usize> {
    let mut ti = start_idx;
    let mut pi = 0usize;
    let mut star_pi: Option<usize> = None;
    let mut star_ti: usize = 0;

    while pi < pattern.len() {
        let p = pattern[pi];
        if p == '*' {
            star_pi = Some(pi);
            star_ti = ti;
            pi += 1;
        } else if ti < chars.len() && (p == '?' || p == chars[ti].1) {
            ti += 1;
            pi += 1;
        } else {
            let sp = star_pi?;
            star_ti += 1;
            if star_ti > chars.len() {
                return None;
            }
            ti = star_ti;
            pi = sp + 1;
        }
    }
    Some(ti)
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
        for hit in &hits {
            assert!(!hit.snippet.is_empty());
            assert!(hit.snippet.len() <= MAX_SNIPPET_BYTES);
        }
    }

    #[test]
    fn snippet_is_bounded_utf8_safe_and_contains_match_context() {
        let mut buf = ScrollbackBuffer::new(100);
        let long = format!("{}ZLOTY{}", "ą".repeat(80), "🚀".repeat(40));
        buf.push_back(make_msg(1, "alice", &long));

        let hits = search_scrollback(&buf, "ZLOTY", 10);
        assert_eq!(hits.len(), 1);
        assert!(hits[0].snippet.len() <= MAX_SNIPPET_BYTES);
        assert!(hits[0].snippet.contains("ZLOTY"));
        for ch in hits[0].snippet.chars() {
            assert!(ch.is_alphabetic() || ch.is_whitespace() || ch == '🚀');
        }
    }

    #[test]
    fn snippet_match_offsets_are_relative_to_snippet() {
        let mut buf = ScrollbackBuffer::new(100);
        let long = format!("{}ZLOTY{}", "ą".repeat(80), "🚀".repeat(40));
        buf.push_back(make_msg(1, "alice", &long));

        let hits = search_scrollback(&buf, "ZLOTY", 10);
        assert_eq!(hits.len(), 1);
        let hit = &hits[0];
        assert_eq!(hit.sender, "alice");
        assert_eq!(hit.timestamp_ms, 1000);
        assert!(hit.match_start > hit.snippet_match_start);
        let highlighted = &hit.snippet[hit.snippet_match_start..hit.snippet_match_end];
        assert_eq!(highlighted, "ZLOTY");
    }

    #[test]
    fn from_only_filter_returns_sender_messages() {
        let mut buf = ScrollbackBuffer::new(100);
        buf.push_back(make_msg(1, "alice", "hello world"));
        buf.push_back(make_msg(2, "bob", "hello again"));

        let hits = search_scrollback(&buf, "from:ALICE", 10);
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].msg_id, MsgId(1));
        assert_eq!(hits[0].snippet_match_start, 0);
        assert_eq!(hits[0].snippet_match_end, 0);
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

    #[test]
    fn parses_iso_dates_and_rejects_invalid_ones() {
        assert_eq!(parse_iso_date_utc_ms("1970-01-01"), Some(0));
        assert_eq!(parse_iso_date_utc_ms("2026-12-01"), Some(1_796_083_200_000));
        assert_eq!(parse_iso_date_utc_ms("2024-02-29"), Some(1_709_164_800_000));
        assert_eq!(parse_iso_date_utc_ms("2026-02-29"), None);
        assert_eq!(parse_iso_date_utc_ms("2026-13-01"), None);
        assert_eq!(parse_iso_date_utc_ms("not-a-date"), None);

        let parsed = ParsedSearchQuery::parse("from:alice after:2026-12-01 before:bad rust*");
        assert_eq!(parsed.from_nick.as_deref(), Some("alice"));
        assert_eq!(parsed.after_ts, Some(1_796_083_200_000));
        assert_eq!(parsed.before_ts, None);
        assert_eq!(parsed.invalid_dates, vec!["before:bad"]);
        assert!(parsed.wildcard);
        assert_eq!(parsed.needle, "rust*");
    }

    #[test]
    fn filters_by_before_and_after_dates_combined_with_from_and_needle() {
        let mut buf = ScrollbackBuffer::new(100);
        let mut m1 = make_msg(1, "alice", "hello rust");
        m1.timestamp_ms = parse_iso_date_utc_ms("2026-11-30").unwrap();
        let mut m2 = make_msg(2, "alice", "hello rust");
        m2.timestamp_ms = parse_iso_date_utc_ms("2026-12-01").unwrap();
        let mut m3 = make_msg(3, "bob", "hello rust");
        m3.timestamp_ms = parse_iso_date_utc_ms("2026-12-02").unwrap();
        let mut m4 = make_msg(4, "alice", "hello rust");
        m4.timestamp_ms = parse_iso_date_utc_ms("2026-12-05").unwrap();
        buf.push_back(m1);
        buf.push_back(m2);
        buf.push_back(m3);
        buf.push_back(m4);

        let hits = search_scrollback(
            &buf,
            "from:alice after:2026-12-01 before:2026-12-05 rust",
            10,
        );
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].msg_id, MsgId(2));
    }

    #[test]
    fn wildcard_matching_supports_star_and_question_without_redos() {
        let mut buf = ScrollbackBuffer::new(100);
        buf.push_back(make_msg(1, "alice", "hello wonderful world"));
        buf.push_back(make_msg(2, "bob", "cat and cot and cut"));
        buf.push_back(make_msg(3, "carol", &"a".repeat(200)));

        let hits_star = search_scrollback(&buf, "hello*world", 10);
        assert_eq!(hits_star.len(), 1);
        assert_eq!(hits_star[0].msg_id, MsgId(1));

        let hits_q = search_scrollback(&buf, "c?t", 10);
        assert_eq!(hits_q.len(), 1);
        assert_eq!(hits_q[0].msg_id, MsgId(2));

        let start = Instant::now();
        let hits_evil = search_scrollback(&buf, "a*a*a*a*a*a*a*a*a*a*b", 10);
        assert!(hits_evil.is_empty());
        assert!(
            start.elapsed().as_millis() < 50,
            "wildcard search took {:?}, expected < 50ms",
            start.elapsed()
        );
    }
}
