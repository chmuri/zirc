//! Priority Token Bucket rate limiter for outbound IRC lines.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

/// Default burst capacity (frames allowed back-to-back).
pub const DEFAULT_BURST: usize = 4;
/// Default refill interval per token (1 frame / 600 ms).
pub const DEFAULT_REFILL_INTERVAL: Duration = Duration::from_millis(600);
/// Hard upper bound on queued outbound frames across all priorities.
pub const MAX_QUEUE_CAPACITY: usize = 256;

/// Outbound command priority tiers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Priority {
    /// Keep-alive commands (`PONG`, `PING`).
    Critical = 0,
    /// Connection/session control (`QUIT`, `CAP`, `AUTHENTICATE`).
    Control = 1,
    /// Interactive navigation (`JOIN`, `PART`, `NICK`, `MODE`, `CHATHISTORY`).
    Interactive = 2,
    /// Regular messaging (`PRIVMSG`, `NOTICE`, `TAGMSG`).
    Normal = 3,
}

/// Classifies an IRC command name into its outbound priority tier.
#[must_use]
pub fn classify_command(command: &str) -> Priority {
    match command.to_ascii_uppercase().as_str() {
        "PONG" | "PING" => Priority::Critical,
        "QUIT" | "CAP" | "AUTHENTICATE" => Priority::Control,
        "JOIN" | "PART" | "NICK" | "MODE" | "CHATHISTORY" => Priority::Interactive,
        _ => Priority::Normal,
    }
}

/// Error returned when the outbound queue has reached its hard capacity.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct QueueFull;

/// Four-tier priority queue paired with a Token Bucket rate limiter.
#[derive(Debug)]
pub struct RateLimiter {
    burst: usize,
    refill_interval: Duration,
    max_capacity: usize,
    tokens: usize,
    last_refill: Instant,
    queues: [VecDeque<String>; 4],
}

impl Default for RateLimiter {
    fn default() -> Self {
        Self::new(DEFAULT_BURST, DEFAULT_REFILL_INTERVAL, MAX_QUEUE_CAPACITY)
    }
}

impl RateLimiter {
    /// Creates a new rate limiter with the given burst, refill interval, and hard queue cap.
    #[must_use]
    pub fn new(burst: usize, refill_interval: Duration, max_capacity: usize) -> Self {
        Self {
            burst: burst.max(1),
            refill_interval,
            max_capacity: max_capacity.max(1),
            tokens: burst.max(1),
            last_refill: Instant::now(),
            queues: [
                VecDeque::new(),
                VecDeque::new(),
                VecDeque::new(),
                VecDeque::new(),
            ],
        }
    }

    /// Total number of queued frames across all priority tiers.
    #[must_use]
    pub fn len(&self) -> usize {
        self.queues.iter().map(VecDeque::len).sum()
    }

    /// Returns `true` if no frames are queued.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Enqueues an outbound IRC line with the specified priority.
    pub fn enqueue(&mut self, priority: Priority, line: String) -> Result<(), QueueFull> {
        if self.len() >= self.max_capacity {
            if priority < Priority::Normal && !self.queues[Priority::Normal as usize].is_empty() {
                // Evict the oldest Normal frame so higher-priority traffic gets through.
                let _ = self.queues[Priority::Normal as usize].pop_front();
            } else {
                return Err(QueueFull);
            }
        }
        self.queues[priority as usize].push_back(line);
        Ok(())
    }

    /// Pops the highest-priority ready line if a token is available.
    ///
    /// `Critical` frames (`PONG`/`PING`) are always dispatched immediately without
    /// waiting for normal rate-limit tokens.
    pub fn pop_ready(&mut self, now: Instant) -> Option<String> {
        self.refill(now);

        if let Some(line) = self.queues[Priority::Critical as usize].pop_front() {
            return Some(line);
        }

        if self.tokens == 0 {
            return None;
        }

        for tier in [Priority::Control, Priority::Interactive, Priority::Normal] {
            if let Some(line) = self.queues[tier as usize].pop_front() {
                self.tokens -= 1;
                return Some(line);
            }
        }

        None
    }

    fn refill(&mut self, now: Instant) {
        if self.refill_interval.is_zero() {
            self.tokens = self.burst;
            self.last_refill = now;
            return;
        }
        let elapsed = now.saturating_duration_since(self.last_refill);
        let added = (elapsed.as_nanos() / self.refill_interval.as_nanos()) as usize;
        if added > 0 {
            self.tokens = (self.tokens + added).min(self.burst);
            self.last_refill = now;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pong_always_preempts_100_privmsg() {
        let mut rl = RateLimiter::default();
        for i in 0..100 {
            rl.enqueue(Priority::Normal, format!("PRIVMSG #a :msg {i}"))
                .expect("enqueue");
        }
        rl.enqueue(Priority::Critical, "PONG :keepalive".to_string())
            .expect("enqueue pong");

        let now = Instant::now();
        assert_eq!(rl.pop_ready(now), Some("PONG :keepalive".to_string()));
    }

    #[test]
    fn hard_cap_rejects_excess_normal_frames() {
        let mut rl = RateLimiter::new(4, Duration::from_millis(600), 256);
        for i in 0..256 {
            rl.enqueue(Priority::Normal, format!("PRIVMSG #a :{i}"))
                .expect("within cap");
        }
        assert_eq!(
            rl.enqueue(Priority::Normal, "PRIVMSG #a :overflow".to_string()),
            Err(QueueFull)
        );
        // Critical can still evict a Normal frame.
        assert!(
            rl.enqueue(Priority::Critical, "PONG :1".to_string())
                .is_ok()
        );
        assert_eq!(rl.len(), 256);
    }

    #[test]
    fn token_bucket_burst_and_refill() {
        let mut rl = RateLimiter::new(2, Duration::from_millis(600), 16);
        let start = Instant::now();
        rl.enqueue(Priority::Normal, "PRIVMSG #a :1".to_string())
            .expect("1");
        rl.enqueue(Priority::Normal, "PRIVMSG #a :2".to_string())
            .expect("2");
        rl.enqueue(Priority::Normal, "PRIVMSG #a :3".to_string())
            .expect("3");

        assert!(rl.pop_ready(start).is_some());
        assert!(rl.pop_ready(start).is_some());
        assert!(rl.pop_ready(start).is_none());
        assert!(rl.pop_ready(start + Duration::from_millis(600)).is_some());
    }
}
