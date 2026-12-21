//! Safe Linux desktop notification dispatch via `notify-send`.
//!
//! Spawns `notify-send` strictly via argv (`Command::new("notify-send").args(...)`)
//! with no shell invocation, control-character sanitization, length truncation,
//! policy gating (DND, mute, focus suppression, mention/DM rules), and
//! per-channel rate limiting. Gracefully degrades when `notify-send` is absent.

use std::collections::HashMap;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// Application name passed to `notify-send`.
const NOTIFY_APP_NAME: &str = "zirc";
/// Maximum Unicode scalar values kept in notification titles.
pub const MAX_TITLE_CHARS: usize = 64;
/// Maximum Unicode scalar values kept in notification bodies.
pub const MAX_BODY_CHARS: usize = 100;
/// Default minimum interval between notifications for the same channel.
pub const DEFAULT_THROTTLE: Duration = Duration::from_secs(2);
/// Default notification expire time in milliseconds.
pub const DEFAULT_TIMEOUT_MS: u32 = 5000;
/// Upper bound on tracked channels in the rate limiter to prevent unbounded growth.
const MAX_TRACKED_CHANNELS: usize = 256;

/// Policy controlling whether desktop notifications should be emitted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NotificationPolicy {
    pub enabled: bool,
    pub mentions_only: bool,
    pub dm_enabled: bool,
    pub dnd: bool,
    pub suppress_when_focused: bool,
}

impl Default for NotificationPolicy {
    fn default() -> Self {
        Self {
            enabled: true,
            mentions_only: true,
            dm_enabled: true,
            dnd: false,
            suppress_when_focused: true,
        }
    }
}

/// Incoming notification request from the UI bridge.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NotificationRequest {
    pub channel_key: String,
    pub title: String,
    pub body: String,
    pub is_mention: bool,
    pub is_dm: bool,
    pub is_muted: bool,
    pub is_self: bool,
}

/// Sanitizes untrusted IRC text for display in a desktop notification.
///
/// Replaces newlines/tabs with spaces, strips remaining control characters,
/// collapses consecutive whitespace, trims edges, and truncates to `max_chars`
/// Unicode scalar values (appending `…` when truncated).
pub fn sanitize_notification_text(raw: &str, max_chars: usize) -> String {
    if max_chars == 0 {
        return String::new();
    }
    let mut cleaned = String::with_capacity(raw.len().min(max_chars.saturating_mul(4)));
    let mut prev_space = true;
    for ch in raw.chars() {
        if matches!(ch, '\n' | '\r' | '\t') || ch.is_whitespace() {
            if !prev_space {
                cleaned.push(' ');
                prev_space = true;
            }
            continue;
        }
        if ch.is_control() {
            continue;
        }
        cleaned.push(ch);
        prev_space = false;
    }
    while cleaned.ends_with(' ') {
        cleaned.pop();
    }

    let char_count = cleaned.chars().count();
    if char_count <= max_chars {
        return cleaned;
    }
    if max_chars == 1 {
        return "…".to_owned();
    }
    let mut out = String::with_capacity(max_chars.saturating_mul(4));
    for ch in cleaned.chars().take(max_chars - 1) {
        out.push(ch);
    }
    out.push('…');
    out
}

/// Evaluates whether a notification request passes the current policy.
pub fn should_notify(
    policy: &NotificationPolicy,
    req: &NotificationRequest,
    window_focused: bool,
) -> bool {
    if !policy.enabled || policy.dnd || req.is_self || req.is_muted {
        return false;
    }
    if policy.suppress_when_focused && window_focused {
        return false;
    }
    if req.is_dm {
        return policy.dm_enabled;
    }
    if policy.mentions_only {
        return req.is_mention;
    }
    true
}

/// Per-channel flood limiter for desktop notifications.
#[derive(Debug, Clone)]
pub struct NotificationRateLimiter {
    throttle: Duration,
    last_sent: HashMap<String, Instant>,
}

impl NotificationRateLimiter {
    pub fn new(throttle: Duration) -> Self {
        Self {
            throttle,
            last_sent: HashMap::new(),
        }
    }

    /// Returns `true` if a notification for `channel_key` is allowed at `now`.
    pub fn allow(&mut self, channel_key: &str, now: Instant) -> bool {
        if let Some(last) = self.last_sent.get(channel_key) {
            if now.duration_since(*last) < self.throttle {
                return false;
            }
        } else if self.last_sent.len() >= MAX_TRACKED_CHANNELS {
            // Evict expired entries first; if still full, drop oldest key.
            let throttle = self.throttle;
            self.last_sent
                .retain(|_, ts| now.duration_since(*ts) < throttle);
            if self.last_sent.len() >= MAX_TRACKED_CHANNELS {
                if let Some(oldest_key) = self
                    .last_sent
                    .iter()
                    .min_by_key(|(_, ts)| **ts)
                    .map(|(k, _)| k.clone())
                {
                    self.last_sent.remove(&oldest_key);
                }
            }
        }
        self.last_sent.insert(channel_key.to_owned(), now);
        true
    }
}

/// Builds the argument vector for `notify-send` without invoking a shell.
///
/// Always includes `--` before title and body so strings starting with `-`
/// cannot be interpreted as command-line flags.
pub fn build_notify_send_args(title: &str, body: &str, timeout_ms: u32) -> Vec<String> {
    let safe_title = sanitize_notification_text(title, MAX_TITLE_CHARS);
    let safe_body = sanitize_notification_text(body, MAX_BODY_CHARS);
    let title_arg = if safe_title.is_empty() {
        NOTIFY_APP_NAME.to_owned()
    } else {
        safe_title
    };
    vec![
        format!("--app-name={NOTIFY_APP_NAME}"),
        format!("--expire-time={timeout_ms}"),
        "--icon=zirc".to_owned(),
        "--".to_owned(),
        title_arg,
        safe_body,
    ]
}

/// Spawns `notify-send` asynchronously with sanitized argv arguments.
///
/// Returns `false` gracefully when `notify-send` is not installed or fails
/// to spawn. Never blocks waiting for the child process.
pub fn send_desktop_notification(title: &str, body: &str) -> bool {
    let args = build_notify_send_args(title, body, DEFAULT_TIMEOUT_MS);
    Command::new("notify-send")
        .args(&args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitize_strips_control_chars_and_collapses_whitespace() {
        let input = "  hello\x00\x07\r\n\tworld\n\n!  ";
        assert_eq!(sanitize_notification_text(input, 100), "hello world !");
    }

    #[test]
    fn sanitize_truncates_with_ellipsis_on_unicode_boundaries() {
        let input = "zażółć gęślą jaźń";
        let out = sanitize_notification_text(input, 10);
        assert_eq!(out.chars().count(), 10);
        assert!(out.ends_with('…'));
        assert_eq!(sanitize_notification_text("abc", 0), "");
        assert_eq!(sanitize_notification_text("abc", 1), "…");
    }

    #[test]
    fn should_notify_respects_policy_and_flags() {
        let policy = NotificationPolicy::default();
        let mention = NotificationRequest {
            channel_key: "1:10".to_owned(),
            title: "#rust".to_owned(),
            body: "hi".to_owned(),
            is_mention: true,
            is_dm: false,
            is_muted: false,
            is_self: false,
        };
        assert!(should_notify(&policy, &mention, false));
        assert!(!should_notify(&policy, &mention, true));

        let mut dnd = policy;
        dnd.dnd = true;
        assert!(!should_notify(&dnd, &mention, false));

        let mut disabled = policy;
        disabled.enabled = false;
        assert!(!should_notify(&disabled, &mention, false));

        let mut muted = mention.clone();
        muted.is_muted = true;
        assert!(!should_notify(&policy, &muted, false));

        let mut self_msg = mention.clone();
        self_msg.is_self = true;
        assert!(!should_notify(&policy, &self_msg, false));

        let mut regular = mention.clone();
        regular.is_mention = false;
        assert!(!should_notify(&policy, &regular, false));

        let mut all_msgs = policy;
        all_msgs.mentions_only = false;
        assert!(should_notify(&all_msgs, &regular, false));

        let dm = NotificationRequest {
            is_dm: true,
            is_mention: false,
            ..regular
        };
        assert!(should_notify(&policy, &dm, false));
        let mut no_dm = policy;
        no_dm.dm_enabled = false;
        assert!(!should_notify(&no_dm, &dm, false));
    }

    #[test]
    fn rate_limiter_throttles_per_channel() {
        let mut limiter = NotificationRateLimiter::new(Duration::from_secs(2));
        let t0 = Instant::now();
        assert!(limiter.allow("1:10", t0));
        assert!(!limiter.allow("1:10", t0 + Duration::from_millis(500)));
        assert!(limiter.allow("1:20", t0 + Duration::from_millis(500)));
        assert!(limiter.allow("1:10", t0 + Duration::from_secs(2)));
    }

    #[test]
    fn build_notify_send_args_uses_terminator_and_sanitizes() {
        let args = build_notify_send_args("--urgent\nmsg", "-h int:x:1\x07", 3000);
        assert_eq!(args[0], "--app-name=zirc");
        assert_eq!(args[1], "--expire-time=3000");
        assert_eq!(args[2], "--icon=zirc");
        assert_eq!(args[3], "--");
        assert_eq!(args[4], "--urgent msg");
        assert_eq!(args[5], "-h int:x:1");
    }
}
