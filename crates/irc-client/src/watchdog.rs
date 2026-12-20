//! Keep-alive `PING`/`PONG` watchdog for detecting half-open TCP connections.
//!
//! Accepts an injectable [`Instant`] on every method so tests can verify timing
//! deterministically without sleeping.

use std::time::{Duration, Instant};

/// Action returned by [`PingWatchdog::poll`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WatchdogAction {
    /// Connection is healthy; nothing to send.
    Idle,
    /// Socket has been silent long enough; send `PING <token>`.
    SendPing(String),
    /// No matching `PONG` arrived within the timeout window; treat connection as dead.
    TimedOut,
}

/// Tracks socket activity and outstanding `PING zirc-<token>` probes.
#[derive(Debug, Clone)]
pub struct PingWatchdog {
    idle_interval: Duration,
    ping_timeout: Duration,
    last_activity: Instant,
    pending_ping: Option<(String, Instant)>,
    counter: u64,
}

impl PingWatchdog {
    /// Creates a new watchdog anchored at `now`.
    pub fn new(idle_interval: Duration, ping_timeout: Duration, now: Instant) -> Self {
        Self {
            idle_interval,
            ping_timeout,
            last_activity: now,
            pending_ping: None,
            counter: 0,
        }
    }

    /// Records any inbound traffic from the server, clearing any pending ping timeout.
    pub fn on_activity(&mut self, now: Instant) {
        self.last_activity = now;
        self.pending_ping = None;
    }

    /// Records a `PONG` reply with `token`. Returns `true` if it matched the pending probe.
    pub fn on_pong(&mut self, token: &str, now: Instant) -> bool {
        if let Some((ref expected, _)) = self.pending_ping {
            if expected == token {
                self.pending_ping = None;
                self.last_activity = now;
                return true;
            }
        }
        false
    }

    /// Evaluates whether a `PING` should be sent or the connection has timed out.
    pub fn poll(&mut self, now: Instant) -> WatchdogAction {
        if let Some((_, sent_at)) = &self.pending_ping {
            if now.saturating_duration_since(*sent_at) >= self.ping_timeout {
                return WatchdogAction::TimedOut;
            }
            return WatchdogAction::Idle;
        }

        if now.saturating_duration_since(self.last_activity) >= self.idle_interval {
            self.counter = self.counter.wrapping_add(1);
            let token = format!("zirc-{}", self.counter);
            self.pending_ping = Some((token.clone(), now));
            return WatchdogAction::SendPing(token);
        }

        WatchdogAction::Idle
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sends_ping_after_idle_and_resets_on_matching_pong() {
        let t0 = Instant::now();
        let mut wd = PingWatchdog::new(Duration::from_secs(90), Duration::from_secs(30), t0);

        assert_eq!(wd.poll(t0 + Duration::from_secs(89)), WatchdogAction::Idle);

        let token = match wd.poll(t0 + Duration::from_secs(90)) {
            WatchdogAction::SendPing(tok) => tok,
            other => panic!("expected SendPing, got {other:?}"),
        };
        assert_eq!(token, "zirc-1");

        // Mismatched PONG is ignored.
        assert!(!wd.on_pong("wrong-token", t0 + Duration::from_secs(100)));
        assert_eq!(wd.poll(t0 + Duration::from_secs(119)), WatchdogAction::Idle);

        // Matching PONG clears pending ping.
        assert!(wd.on_pong(&token, t0 + Duration::from_secs(119)));
        assert_eq!(wd.poll(t0 + Duration::from_secs(150)), WatchdogAction::Idle);
    }

    #[test]
    fn times_out_when_no_pong_arrives() {
        let t0 = Instant::now();
        let mut wd = PingWatchdog::new(Duration::from_secs(90), Duration::from_secs(30), t0);

        let action = wd.poll(t0 + Duration::from_secs(90));
        assert!(matches!(action, WatchdogAction::SendPing(_)));

        assert_eq!(wd.poll(t0 + Duration::from_secs(119)), WatchdogAction::Idle);
        assert_eq!(
            wd.poll(t0 + Duration::from_secs(120)),
            WatchdogAction::TimedOut
        );
    }
}
