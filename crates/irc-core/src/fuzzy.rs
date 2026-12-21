//! Deterministic fuzzy quick-switcher (`Ctrl+K`) scoring engine.
//!
//! Scores subsequence matches with bonuses for word boundaries (`#`, `-`, `_`,
//! space, `camelCase`), consecutive characters, prefix matches, unread/mention
//! counts, and recent activity. Tie-breaking is deterministic by label and ID.

use crate::{ChannelId, QuickSwitchItem, QuickSwitchKind, ServerId};

/// Candidate entry supplied to [`rank_quick_switch`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QuickSwitchCandidate {
    /// Owning server.
    pub server_id: ServerId,
    /// Target channel or DM (`ChannelId(0)` for a network entry).
    pub channel_id: ChannelId,
    /// Entry kind.
    pub kind: QuickSwitchKind,
    /// Displayed label (e.g. `#rust-pl`, `alice`, or the network name).
    pub label: String,
    /// Owning network display name for context.
    pub server_name: String,
    /// Unread message count.
    pub unread_count: u32,
    /// Unread mention count.
    pub mention_count: u32,
    /// Unix timestamp in milliseconds of the latest message.
    pub last_activity_ms: u64,
}

/// Computes a fuzzy subsequence score for `query` against `label` with zero heap allocations.
///
/// Returns `None` if `query` is not a subsequence of `label`.
#[must_use]
pub fn fuzzy_score(query: &str, label: &str) -> Option<i32> {
    if query.is_empty() {
        return Some(0);
    }

    let mut q_iter = query.chars().map(|c| c.to_ascii_lowercase());
    let mut target = q_iter.next();
    let mut q_len = 0usize;
    let mut l_len = 0usize;
    let mut prev_char: Option<char> = None;
    let mut prev_match_idx: Option<usize> = None;
    let mut score = 0i32;

    for (l_idx, curr) in label.chars().enumerate() {
        l_len += 1;
        if let Some(q_ch) = target {
            if curr.to_ascii_lowercase() == q_ch {
                score += 10;

                // Prefix bonus.
                if l_idx == 0 && q_len == 0 {
                    score += 20;
                }

                // Consecutive character bonus.
                if prev_match_idx == Some(l_idx.wrapping_sub(1)) {
                    score += 15;
                }

                // Word-boundary bonus (`#`, `-`, `_`, space, `/`, or camelCase jump).
                if let Some(prev) = prev_char {
                    if matches!(prev, '#' | '-' | '_' | ' ' | '/')
                        || (prev.is_lowercase() && curr.is_uppercase())
                    {
                        score += 12;
                    }
                }

                prev_match_idx = Some(l_idx);
                q_len += 1;
                target = q_iter.next();
            }
        }
        prev_char = Some(curr);
    }

    if target.is_none() {
        let len_penalty = i32::try_from(l_len.saturating_sub(q_len))
            .unwrap_or(i32::MAX)
            .min(50);
        Some(score - len_penalty)
    } else {
        None
    }
}

/// Ranks candidates for the `Ctrl+K` quick-switcher and returns up to `limit` items.
#[must_use]
pub fn rank_quick_switch(
    query: &str,
    candidates: &[QuickSwitchCandidate],
    limit: usize,
) -> Vec<QuickSwitchItem> {
    if limit == 0 {
        return Vec::new();
    }

    let mut scored: Vec<(i32, &QuickSwitchCandidate)> = Vec::with_capacity(candidates.len());

    for cand in candidates {
        let Some(base) = fuzzy_score(query, &cand.label) else {
            continue;
        };

        let mention_bonus = i32::try_from(cand.mention_count.min(10)).unwrap_or(10) * 5;
        let unread_bonus = if cand.unread_count > 0 { 4 } else { 0 };
        let recency_bonus = if cand.last_activity_ms > 0 { 2 } else { 0 };

        scored.push((base + mention_bonus + unread_bonus + recency_bonus, cand));
    }

    // Deterministic sort: highest score first, then newer activity, then label, then IDs.
    scored.sort_by(|(sa, a), (sb, b)| {
        sb.cmp(sa)
            .then_with(|| b.last_activity_ms.cmp(&a.last_activity_ms))
            .then_with(|| a.label.cmp(&b.label))
            .then_with(|| a.server_id.cmp(&b.server_id))
            .then_with(|| a.channel_id.cmp(&b.channel_id))
            .then_with(|| a.kind.as_str().cmp(b.kind.as_str()))
    });

    scored
        .into_iter()
        .take(limit)
        .map(|(score, cand)| QuickSwitchItem {
            server_id: cand.server_id,
            channel_id: cand.channel_id,
            kind: cand.kind,
            label: cand.label.clone(),
            server_name: cand.server_name.clone(),
            score,
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use super::*;

    #[test]
    fn prefers_word_boundary_and_consecutive_matches() {
        let boundary = fuzzy_score("rp", "#rust-pl").unwrap_or(-1000);
        let scattered = fuzzy_score("rp", "#random-app-test").unwrap_or(-1000);
        assert!(boundary > scattered, "{boundary} should beat {scattered}");
    }

    #[test]
    fn ranks_mentions_higher_and_is_deterministic() {
        let cands = vec![
            QuickSwitchCandidate {
                server_id: ServerId(1),
                channel_id: ChannelId(1),
                kind: QuickSwitchKind::Channel,
                label: "#rust".to_string(),
                server_name: "Libera".to_string(),
                unread_count: 0,
                mention_count: 0,
                last_activity_ms: 100,
            },
            QuickSwitchCandidate {
                server_id: ServerId(1),
                channel_id: ChannelId(2),
                kind: QuickSwitchKind::Channel,
                label: "#rust".to_string(),
                server_name: "Libera".to_string(),
                unread_count: 3,
                mention_count: 2,
                last_activity_ms: 100,
            },
        ];

        let ranked = rank_quick_switch("rust", &cands, 10);
        assert_eq!(ranked.len(), 2);
        assert_eq!(ranked[0].channel_id, ChannelId(2));
        assert_eq!(ranked[1].channel_id, ChannelId(1));
    }

    #[test]
    fn ranks_1000_entries_under_2ms() {
        let cands: Vec<QuickSwitchCandidate> = (0..1_000u64)
            .map(|i| QuickSwitchCandidate {
                server_id: ServerId(1),
                channel_id: ChannelId(i),
                kind: QuickSwitchKind::Channel,
                label: format!("#channel-name-{i}-rust"),
                server_name: "Libera".to_string(),
                unread_count: (i % 5) as u32,
                mention_count: (i % 3) as u32,
                last_activity_ms: i * 1_000,
            })
            .collect();

        let start = Instant::now();
        let ranked = rank_quick_switch("cnr", &cands, 10);
        let elapsed = start.elapsed();

        assert_eq!(ranked.len(), 10);
        #[cfg(not(debug_assertions))]
        assert!(
            elapsed.as_millis() < 2,
            "ranking took {elapsed:?}, expected < 2ms in release"
        );
        #[cfg(debug_assertions)]
        assert!(
            elapsed.as_millis() < 50,
            "ranking took {elapsed:?}, expected < 50ms in debug"
        );
    }
}
