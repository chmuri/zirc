//! Streaming TCP line framer with hard overflow protection.

use crate::MAX_LINE_LEN;

/// Buffers incoming TCP byte chunks and yields complete IRC lines.
///
/// Handles both standard `\r\n` and degraded `\n` line endings. When an incoming
/// line exceeds `max_line_len`, it is discarded safely and the framer resynchronizes
/// at the next `\n`.
#[derive(Debug, Clone)]
pub struct LineFramer {
    buf: Vec<u8>,
    max_line_len: usize,
    discarding_overflow: bool,
}

impl Default for LineFramer {
    fn default() -> Self {
        Self::new(MAX_LINE_LEN)
    }
}

impl LineFramer {
    /// Creates a new [`LineFramer`] with the given maximum line length in bytes.
    pub fn new(max_line_len: usize) -> Self {
        Self {
            buf: Vec::new(),
            max_line_len,
            discarding_overflow: false,
        }
    }

    /// Feeds incoming bytes into the framer and returns all complete lines extracted.
    ///
    /// Lines that exceed `max_line_len` are dropped; the framer skips bytes until
    /// the next `\n` so subsequent lines remain intact.
    pub fn push(&mut self, chunk: &[u8]) -> Vec<Vec<u8>> {
        let mut lines = Vec::new();
        let mut data = chunk;

        while !data.is_empty() {
            if self.discarding_overflow {
                if let Some(nl) = data.iter().position(|&b| b == b'\n') {
                    self.discarding_overflow = false;
                    data = &data[nl + 1..];
                } else {
                    break;
                }
                continue;
            }

            if let Some(nl) = data.iter().position(|&b| b == b'\n') {
                let segment = &data[..nl];
                data = &data[nl + 1..];

                if self.buf.len().saturating_add(segment.len()) > self.max_line_len {
                    self.buf.clear();
                    continue;
                }

                self.buf.extend_from_slice(segment);
                if self.buf.last() == Some(&b'\r') {
                    self.buf.pop();
                }
                lines.push(std::mem::take(&mut self.buf));
            } else {
                if self.buf.len().saturating_add(data.len()) > self.max_line_len {
                    self.buf.clear();
                    self.discarding_overflow = true;
                } else {
                    self.buf.extend_from_slice(data);
                }
                break;
            }
        }

        lines
    }

    /// Returns the number of currently buffered incomplete bytes.
    pub fn buffered_len(&self) -> usize {
        self.buf.len()
    }
}
