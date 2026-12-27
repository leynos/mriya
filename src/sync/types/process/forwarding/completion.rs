//! Completion-record filter for displayed stderr bytes.
//!
//! Bytes that may begin a matching record are held until the line resolves;
//! everything else is released as soon as it cannot be part of that record.

use crate::sync::COMPLETION_RECORD_PREFIX;

/// Filters one invocation's completion record out of displayed stderr bytes.
pub(super) struct CompletionFilter {
    /// Exact prefix that starts a matching record line.
    prefix: Vec<u8>,
    /// Bytes held back while awaiting the rest of a candidate record.
    pending: Vec<u8>,
}

impl CompletionFilter {
    /// Builds a filter for `nonce`.
    pub(super) fn new(nonce: &str) -> Self {
        Self {
            prefix: format!("\n{COMPLETION_RECORD_PREFIX}{nonce}:").into_bytes(),
            pending: Vec::new(),
        }
    }

    /// Consumes `chunk`, returning bytes that may be displayed.
    pub(super) fn consume(&mut self, chunk: &[u8], eof: bool) -> Vec<u8> {
        self.pending.extend_from_slice(chunk);
        let mut visible = Vec::new();
        loop {
            let next_index = find_subslice(&self.pending, &self.prefix);
            let Some(index) = next_index else {
                self.drain_unmatched(&mut visible, eof);
                break;
            };
            visible.extend(self.pending.drain(..index));
            if !self.consume_candidate(&mut visible, eof) {
                break;
            }
        }
        visible
    }

    /// Releases bytes that cannot begin a matching completion record.
    fn drain_unmatched(&mut self, visible: &mut Vec<u8>, eof: bool) {
        if eof {
            visible.extend_from_slice(&self.pending);
            self.pending.clear();
            return;
        }
        let keep = partial_prefix_suffix(&self.pending, &self.prefix);
        let release = self.pending.len() - keep;
        visible.extend(self.pending.drain(..release));
    }

    /// Handles the record candidate at the start of `pending`.
    ///
    /// Returns whether scanning should continue.
    fn consume_candidate(&mut self, visible: &mut Vec<u8>, eof: bool) -> bool {
        let after_prefix = self.prefix.len();
        let tail = self.pending.get(after_prefix..).unwrap_or_default();
        let Some(newline) = tail.iter().position(|byte| *byte == b'\n') else {
            if eof {
                // An incomplete line that starts with the exact control prefix
                // is a truncated control record, not workload output.
                self.pending.clear();
            }
            return false;
        };
        let end = after_prefix + newline + 1;
        let status = tail.get(..newline).unwrap_or_default();
        let valid = std::str::from_utf8(status)
            .ok()
            .and_then(|text| text.parse::<u16>().ok())
            .is_some_and(|value| value <= 255);
        if valid {
            self.pending.drain(..end);
            return true;
        }
        // Not a valid completion line: release the whole line and continue
        // scanning from the next byte so real output survives.
        visible.extend(self.pending.drain(..end));
        true
    }
}

/// Finds the first occurrence of `needle` in `haystack`.
fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || haystack.len() < needle.len() {
        return None;
    }
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

/// Returns the longest suffix of `bytes` that is a prefix of `pattern`.
fn partial_prefix_suffix(bytes: &[u8], pattern: &[u8]) -> usize {
    let max = bytes.len().min(pattern.len().saturating_sub(1));
    (1..=max)
        .rev()
        .find(|&length| {
            bytes
                .get(bytes.len() - length..)
                .zip(pattern.get(..length))
                .is_some_and(|(suffix, prefix)| suffix == prefix)
        })
        .unwrap_or(0)
}
