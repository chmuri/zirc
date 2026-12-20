//! Event batching and coalescing between the network engine and the UI thread.

use std::time::{Duration, Instant};

/// Default coalescing window (60 Hz frame budget).
pub const DEFAULT_BATCH_WINDOW: Duration = Duration::from_millis(16);
/// Default maximum number of events buffered before forcing a flush.
pub const DEFAULT_BATCH_MAX_EVENTS: usize = 64;

/// Coalescable event emitted from the network engine toward the UI.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BatchEvent {
    /// One or more messages appended to a channel/buffer.
    MessagesAppended {
        /// Target channel or nick buffer name.
        target: String,
        /// Ordered message IDs or display payloads.
        items: Vec<String>,
    },
    /// Incremental member-list updates for a channel.
    MembersDelta {
        /// Channel name.
        channel: String,
        /// Nicknames joined or updated.
        added: Vec<String>,
        /// Nicknames parted or kicked.
        removed: Vec<String>,
    },
    /// Boundary marker corresponding to an IRCv3 `BATCH` end.
    BatchBoundary,
    /// Any other opaque event that must preserve ordering.
    Other(String),
}

/// Groups engine events into 16 ms / 64-event batches and coalesces adjacent updates.
#[derive(Debug)]
pub struct EventBatcher {
    window: Duration,
    max_events: usize,
    buffer: Vec<BatchEvent>,
    raw_count: usize,
    opened_at: Option<Instant>,
}

impl Default for EventBatcher {
    fn default() -> Self {
        Self::new(DEFAULT_BATCH_WINDOW, DEFAULT_BATCH_MAX_EVENTS)
    }
}

impl EventBatcher {
    /// Creates a new batcher with the given time window and event threshold.
    #[must_use]
    pub fn new(window: Duration, max_events: usize) -> Self {
        Self {
            window,
            max_events: max_events.max(1),
            buffer: Vec::new(),
            raw_count: 0,
            opened_at: None,
        }
    }

    /// Pushes an event into the batcher and returns a flushed batch if a threshold is hit.
    pub fn push(&mut self, event: BatchEvent, now: Instant) -> Option<Vec<BatchEvent>> {
        if self.opened_at.is_none() {
            self.opened_at = Some(now);
        }

        let is_boundary = matches!(event, BatchEvent::BatchBoundary);
        self.raw_count += 1;
        self.coalesce_push(event);

        if is_boundary || self.raw_count >= self.max_events || self.window_elapsed(now) {
            return Some(self.flush());
        }
        None
    }

    /// Flushes the current batch if its time window has elapsed.
    pub fn flush_if_due(&mut self, now: Instant) -> Option<Vec<BatchEvent>> {
        if !self.buffer.is_empty() && self.window_elapsed(now) {
            return Some(self.flush());
        }
        None
    }

    /// Forces an immediate flush of all buffered events.
    pub fn flush(&mut self) -> Vec<BatchEvent> {
        self.opened_at = None;
        self.raw_count = 0;
        std::mem::take(&mut self.buffer)
    }

    /// Returns `true` if there are no buffered events.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.buffer.is_empty()
    }

    fn window_elapsed(&self, now: Instant) -> bool {
        self.opened_at
            .is_some_and(|start| now.saturating_duration_since(start) >= self.window)
    }

    fn coalesce_push(&mut self, event: BatchEvent) {
        match (self.buffer.last_mut(), event) {
            (
                Some(BatchEvent::MessagesAppended {
                    target: prev_target,
                    items: prev_items,
                }),
                BatchEvent::MessagesAppended { target, items },
            ) if *prev_target == target => {
                prev_items.extend(items);
            }
            (
                Some(BatchEvent::MembersDelta {
                    channel: prev_ch,
                    added: prev_added,
                    removed: prev_removed,
                }),
                BatchEvent::MembersDelta {
                    channel,
                    added,
                    removed,
                },
            ) if *prev_ch == channel => {
                prev_added.extend(added);
                prev_removed.extend(removed);
            }
            (_, ev) => self.buffer.push(ev),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn coalesces_adjacent_messages_and_members_deltas() {
        let now = Instant::now();
        let mut batcher = EventBatcher::default();

        assert!(
            batcher
                .push(
                    BatchEvent::MessagesAppended {
                        target: "#zirc".to_string(),
                        items: vec!["m1".to_string()],
                    },
                    now,
                )
                .is_none()
        );
        assert!(
            batcher
                .push(
                    BatchEvent::MessagesAppended {
                        target: "#zirc".to_string(),
                        items: vec!["m2".to_string()],
                    },
                    now,
                )
                .is_none()
        );
        assert!(
            batcher
                .push(
                    BatchEvent::MembersDelta {
                        channel: "#zirc".to_string(),
                        added: vec!["alice".to_string()],
                        removed: vec![],
                    },
                    now,
                )
                .is_none()
        );
        assert!(
            batcher
                .push(
                    BatchEvent::MembersDelta {
                        channel: "#zirc".to_string(),
                        added: vec![],
                        removed: vec!["bob".to_string()],
                    },
                    now,
                )
                .is_none()
        );

        let flushed = batcher.flush();
        assert_eq!(flushed.len(), 2);
        assert_eq!(
            flushed[0],
            BatchEvent::MessagesAppended {
                target: "#zirc".to_string(),
                items: vec!["m1".to_string(), "m2".to_string()],
            }
        );
        assert_eq!(
            flushed[1],
            BatchEvent::MembersDelta {
                channel: "#zirc".to_string(),
                added: vec!["alice".to_string()],
                removed: vec!["bob".to_string()],
            }
        );
    }

    #[test]
    fn flushes_on_64_events_window_and_boundary() {
        let start = Instant::now();
        let mut batcher = EventBatcher::default();

        let mut flushed = None;
        for i in 0..64 {
            flushed = batcher.push(BatchEvent::Other(format!("ev-{i}")), start);
        }
        assert_eq!(flushed.expect("64-event flush").len(), 64);

        assert!(
            batcher
                .push(BatchEvent::Other("a".to_string()), start)
                .is_none()
        );
        assert!(
            batcher
                .flush_if_due(start + Duration::from_millis(10))
                .is_none()
        );
        assert_eq!(
            batcher
                .flush_if_due(start + Duration::from_millis(16))
                .expect("window flush")
                .len(),
            1
        );

        assert!(batcher.push(BatchEvent::BatchBoundary, start).is_some());
    }
}
