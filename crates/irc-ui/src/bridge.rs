//! Bridge tying [`WebViewHost`] to pure-`std` JSON IPC encoding/validation.

use irc_core::{Command, EventBatch};

use crate::json_codec::{
    JsonCodecError, decode_command_frame, encode_event_batch, validate_json_frame,
};
use crate::{UiError, WebViewHost};

/// Coordinates event serialization and bounded command validation across a [`WebViewHost`].
#[derive(Debug)]
pub struct UiBridge<H> {
    host: H,
    last_encoded_batch: String,
    dispatched_count: usize,
}

impl<H: WebViewHost> UiBridge<H> {
    /// Creates a new bridge wrapping the supplied host.
    #[must_use]
    pub fn new(host: H) -> Self {
        Self {
            host,
            last_encoded_batch: String::new(),
            dispatched_count: 0,
        }
    }

    /// Serializes `batch` to JSON via `json_codec` and forwards it to the host.
    pub fn dispatch_batch(&mut self, batch: &EventBatch) -> Result<usize, UiError> {
        let encoded = encode_event_batch(batch);
        let len = encoded.len();
        self.host.dispatch_events(batch)?;
        self.last_encoded_batch = encoded;
        self.dispatched_count += 1;
        Ok(len)
    }

    /// Validates a raw JSON command frame received from the frontend.
    pub fn validate_incoming_frame(&self, raw_json: &str) -> Result<(), JsonCodecError> {
        validate_json_frame(raw_json)
    }

    /// Validates, decodes, and pumps a single raw incoming command frame.
    ///
    /// Returns `Ok(None)` for commands that are purely presentational (no
    /// engine command) and propagates malformed or unsupported frames.
    pub fn pump_command_frame(
        &mut self,
        raw_json: &str,
    ) -> Result<Option<Command>, JsonCodecError> {
        validate_json_frame(raw_json)?;
        match decode_command_frame(raw_json) {
            Ok(command) => Ok(Some(command)),
            Err(JsonCodecError::IgnoredCommand(_)) => Ok(None),
            Err(err) => Err(err),
        }
    }

    /// Drains any pending typed commands from the underlying host.
    pub fn poll_commands(&mut self) -> Vec<Command> {
        self.host.poll_commands()
    }

    /// Returns the number of batches dispatched through this bridge.
    #[must_use]
    pub const fn dispatched_count(&self) -> usize {
        self.dispatched_count
    }

    /// Returns the most recently serialized JSON event batch.
    #[must_use]
    pub fn last_encoded_batch(&self) -> &str {
        &self.last_encoded_batch
    }

    /// Returns a shared reference to the wrapped host.
    #[must_use]
    pub const fn host(&self) -> &H {
        &self.host
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::HeadlessHost;

    #[test]
    fn dispatches_and_encodes_event_batch() {
        let mut bridge = UiBridge::new(HeadlessHost::default());
        let len = bridge.dispatch_batch(&EventBatch::default());
        assert_eq!(len, Ok("{\"events\":[]}".len()));
        assert_eq!(bridge.dispatched_count(), 1);
        assert_eq!(bridge.last_encoded_batch(), "{\"events\":[]}");
        assert_eq!(bridge.host().dispatched_batches(), 1);
    }

    #[test]
    fn validates_incoming_json_command_frames() {
        let bridge = UiBridge::new(HeadlessHost::default());
        assert_eq!(bridge.validate_incoming_frame("{\"cmd\":\"ping\"}"), Ok(()));
        assert!(bridge.validate_incoming_frame("{\"broken").is_err());
    }

    #[test]
    fn pumps_decoded_commands_and_ignores_presentational_frames() {
        let mut bridge = UiBridge::new(HeadlessHost::default());
        let decoded = bridge
            .pump_command_frame(r#"{"type":"quick_switch_query","payload":{"query":"rust"}}"#)
            .expect("frame should decode");
        assert!(matches!(decoded, Some(Command::QuickSwitchQuery { .. })));
        let ignored = bridge
            .pump_command_frame(r#"{"type":"cancel_reply","payload":{}}"#)
            .expect("presentational frame should be ignored");
        assert_eq!(ignored, None);
        assert!(bridge.pump_command_frame("{\"broken").is_err());
    }
}
