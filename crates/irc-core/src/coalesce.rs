//! Message coalescing rules for grouping consecutive messages from the same sender.

use crate::NickKey;

/// Default coalescing window: 3 minutes in milliseconds.
pub const DEFAULT_COALESCE_WINDOW_MS: u64 = 3 * 60 * 1_000;

/// Minimum recommended coalescing window: 2 minutes in milliseconds.
pub const MIN_COALESCE_WINDOW_MS: u64 = 2 * 60 * 1_000;

/// Maximum recommended coalescing window: 5 minutes in milliseconds.
pub const MAX_COALESCE_WINDOW_MS: u64 = 5 * 60 * 1_000;

/// Milliseconds in one UTC day.
const MS_PER_DAY: u64 = 86_400 * 1_000;

/// Classification of a chat buffer entry for coalescing decisions.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MessageKind {
    /// Standard `PRIVMSG` chat message.
    Chat,
    /// CTCP `ACTION` (`/me`).
    Action,
    /// `NOTICE` message.
    Notice,
    /// Client/server system event (join, part, topic, error).
    System,
}

/// Metadata required to decide whether two adjacent messages can be grouped.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CoalesceMeta<'a> {
    /// Canonical normalized sender key.
    pub sender_key: &'a NickKey,
    /// Optional IRCv3 account name of the sender.
    pub account: Option<&'a str>,
    /// UTC timestamp in milliseconds since Unix epoch.
    pub timestamp_ms: u64,
    /// Kind of message.
    pub kind: MessageKind,
    /// Optional `+draft/reply` target `msgid`.
    pub reply_to: Option<&'a str>,
}

/// Returns `true` if `next` should be visually coalesced under `prev`.
///
/// Coalescing is broken when:
/// - there is no previous message,
/// - either message is not [`MessageKind::Chat`],
/// - `next` or `prev` is a reply (`reply_to.is_some()`),
/// - the sender key or IRCv3 account changed,
/// - the UTC calendar day changed,
/// - `next.timestamp_ms < prev.timestamp_ms` or the gap exceeds `window_ms`.
#[must_use]
pub fn should_coalesce(
    prev: Option<&CoalesceMeta<'_>>,
    next: &CoalesceMeta<'_>,
    window_ms: u64,
) -> bool {
    let Some(prev) = prev else {
        return false;
    };

    if prev.kind != MessageKind::Chat || next.kind != MessageKind::Chat {
        return false;
    }

    if prev.reply_to.is_some() || next.reply_to.is_some() {
        return false;
    }

    if prev.sender_key != next.sender_key {
        return false;
    }

    if prev.account != next.account {
        return false;
    }

    if prev.timestamp_ms / MS_PER_DAY != next.timestamp_ms / MS_PER_DAY {
        return false;
    }

    match next.timestamp_ms.checked_sub(prev.timestamp_ms) {
        Some(delta) => delta <= window_ms,
        None => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::CaseMapping;

    fn key(nick: &str) -> NickKey {
        NickKey::normalize(nick, CaseMapping::Rfc1459)
    }

    #[test]
    fn coalesces_same_sender_within_window() {
        let alice = key("Alice");
        let prev = CoalesceMeta {
            sender_key: &alice,
            account: Some("alice"),
            timestamp_ms: 1_000_000,
            kind: MessageKind::Chat,
            reply_to: None,
        };
        let next = CoalesceMeta {
            sender_key: &alice,
            account: Some("alice"),
            timestamp_ms: 1_000_000 + DEFAULT_COALESCE_WINDOW_MS,
            kind: MessageKind::Chat,
            reply_to: None,
        };
        assert!(should_coalesce(
            Some(&prev),
            &next,
            DEFAULT_COALESCE_WINDOW_MS
        ));
    }

    #[test]
    fn breaks_group_on_window_day_kind_reply_or_account() {
        let alice = key("Alice");
        let base = CoalesceMeta {
            sender_key: &alice,
            account: Some("alice"),
            timestamp_ms: MS_PER_DAY - 10_000,
            kind: MessageKind::Chat,
            reply_to: None,
        };

        // Outside window.
        let late = CoalesceMeta {
            timestamp_ms: base.timestamp_ms + DEFAULT_COALESCE_WINDOW_MS + 1,
            ..base.clone()
        };
        assert!(!should_coalesce(
            Some(&base),
            &late,
            DEFAULT_COALESCE_WINDOW_MS
        ));

        // Day boundary crossed even within window.
        let next_day = CoalesceMeta {
            timestamp_ms: MS_PER_DAY + 1_000,
            ..base.clone()
        };
        assert!(!should_coalesce(
            Some(&base),
            &next_day,
            DEFAULT_COALESCE_WINDOW_MS
        ));

        // ACTION message.
        let action = CoalesceMeta {
            timestamp_ms: base.timestamp_ms + 1_000,
            kind: MessageKind::Action,
            ..base.clone()
        };
        assert!(!should_coalesce(
            Some(&base),
            &action,
            DEFAULT_COALESCE_WINDOW_MS
        ));

        // Reply message.
        let reply = CoalesceMeta {
            timestamp_ms: base.timestamp_ms + 1_000,
            reply_to: Some("msg-1"),
            ..base.clone()
        };
        assert!(!should_coalesce(
            Some(&base),
            &reply,
            DEFAULT_COALESCE_WINDOW_MS
        ));

        // Account changed.
        let diff_account = CoalesceMeta {
            timestamp_ms: base.timestamp_ms + 1_000,
            account: Some("alice2"),
            ..base.clone()
        };
        assert!(!should_coalesce(
            Some(&base),
            &diff_account,
            DEFAULT_COALESCE_WINDOW_MS
        ));
    }
}
