//! Exponential backoff with decorrelated jitter for automatic reconnection.
//!
//! Uses a tiny internal SplitMix64 PRNG seeded from `SystemTime` and a server ID
//! so no external `rand` dependency is required.

use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// Minimum reconnect delay.
pub const DEFAULT_MIN_DELAY: Duration = Duration::from_secs(1);
/// Maximum reconnect delay.
pub const DEFAULT_MAX_DELAY: Duration = Duration::from_secs(60);
/// Duration a connection must stay healthy before resetting the backoff state.
pub const DEFAULT_STABLE_THRESHOLD: Duration = Duration::from_secs(60);

/// State machine computing reconnect delays with decorrelated jitter.
#[derive(Debug, Clone)]
pub struct ReconnectBackoff {
    min_delay: Duration,
    max_delay: Duration,
    stable_threshold: Duration,
    current_delay: Duration,
    attempt: u32,
    rng_state: u64,
    paused_reason: Option<String>,
}

impl ReconnectBackoff {
    /// Creates a new backoff state machine seeded from wall-clock time and `server_id`.
    pub fn new(server_id: u64) -> Self {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos() as u64)
            .unwrap_or(0x9E37_79B9_7F4A_7C15);
        Self::with_seed(
            DEFAULT_MIN_DELAY,
            DEFAULT_MAX_DELAY,
            DEFAULT_STABLE_THRESHOLD,
            nanos ^ server_id.wrapping_mul(0xBF58_476D_1CE4_E5B9),
        )
    }

    /// Creates a deterministic backoff state machine with explicit bounds and PRNG seed.
    pub fn with_seed(
        min_delay: Duration,
        max_delay: Duration,
        stable_threshold: Duration,
        seed: u64,
    ) -> Self {
        let safe_max = max_delay.max(min_delay);
        let initial_seed = if seed == 0 {
            0x9E37_79B9_7F4A_7C15
        } else {
            seed
        };
        Self {
            min_delay,
            max_delay: safe_max,
            stable_threshold,
            current_delay: min_delay,
            attempt: 0,
            rng_state: initial_seed,
            paused_reason: None,
        }
    }

    /// Computes the next reconnect delay using decorrelated jitter within `[min_delay, max_delay]`.
    ///
    /// Returns `None` if reconnection has been paused due to a permanent failure.
    pub fn next_delay(&mut self) -> Option<Duration> {
        if self.paused_reason.is_some() {
            return None;
        }

        let base_ms = self.min_delay.as_millis() as u64;
        let max_ms = self.max_delay.as_millis() as u64;
        let prev_ms = self.current_delay.as_millis() as u64;

        let upper_ms = prev_ms.saturating_mul(3).max(base_ms).min(max_ms);
        let span = upper_ms.saturating_sub(base_ms);
        let jitter_ms = if span == 0 {
            base_ms
        } else {
            base_ms + (self.next_u64() % (span + 1))
        };

        let delay = Duration::from_millis(jitter_ms.clamp(base_ms, max_ms));
        self.current_delay = delay;
        self.attempt = self.attempt.saturating_add(1);
        Some(delay)
    }

    /// Resets the backoff counter and clears any pause state.
    pub fn reset(&mut self) {
        self.current_delay = self.min_delay;
        self.attempt = 0;
        self.paused_reason = None;
    }

    /// Resets the backoff counter if the connection remained healthy for at least `stable_threshold`.
    pub fn record_disconnect(&mut self, connected_at: Instant, disconnected_at: Instant) -> bool {
        if disconnected_at.saturating_duration_since(connected_at) >= self.stable_threshold {
            self.reset();
            true
        } else {
            false
        }
    }

    /// Stops automatic reconnection after a permanent error (e.g. bad TLS cert or invalid SASL credentials).
    pub fn pause_permanent(&mut self, reason: impl Into<String>) {
        self.paused_reason = Some(reason.into());
    }

    /// Returns the reason automatic reconnection is paused, if any.
    pub fn paused_reason(&self) -> Option<&str> {
        self.paused_reason.as_deref()
    }

    /// Number of reconnect delays issued since the last reset.
    pub fn attempt(&self) -> u32 {
        self.attempt
    }

    fn next_u64(&mut self) -> u64 {
        self.rng_state = self.rng_state.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.rng_state;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn delays_stay_within_min_and_max_bounds() {
        let mut backoff = ReconnectBackoff::with_seed(
            Duration::from_secs(1),
            Duration::from_secs(60),
            Duration::from_secs(60),
            42,
        );
        for _ in 0..32 {
            let delay = backoff.next_delay().expect("backoff should not be paused");
            assert!(delay >= Duration::from_secs(1));
            assert!(delay <= Duration::from_secs(60));
        }
        assert_eq!(backoff.attempt(), 32);
    }

    #[test]
    fn reset_after_stable_connection() {
        let mut backoff = ReconnectBackoff::with_seed(
            Duration::from_secs(1),
            Duration::from_secs(60),
            Duration::from_secs(60),
            7,
        );
        let _ = backoff.next_delay();
        let _ = backoff.next_delay();
        assert_eq!(backoff.attempt(), 2);

        let t0 = Instant::now();
        assert!(!backoff.record_disconnect(t0, t0 + Duration::from_secs(59)));
        assert_eq!(backoff.attempt(), 2);

        assert!(backoff.record_disconnect(t0, t0 + Duration::from_secs(60)));
        assert_eq!(backoff.attempt(), 0);
    }

    #[test]
    fn permanent_error_pauses_reconnect_until_reset() {
        let mut backoff = ReconnectBackoff::new(99);
        backoff.pause_permanent("certificate expired");
        assert_eq!(backoff.next_delay(), None);
        assert_eq!(backoff.paused_reason(), Some("certificate expired"));

        backoff.reset();
        assert_eq!(backoff.paused_reason(), None);
        assert!(backoff.next_delay().is_some());
    }
}
