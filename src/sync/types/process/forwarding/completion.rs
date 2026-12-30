//! Completion-record filter for displayed stderr bytes.
//!
//! Bytes that may begin a matching record are held until the line resolves;
//! everything else is released as soon as it cannot be part of that record.
//! A malformed record line is displayed but still ends at a line boundary, so
//! a valid record immediately after it is still found and withheld.

use crate::sync::COMPLETION_RECORD_PREFIX;

/// Filters one invocation's completion record out of displayed stderr bytes.
pub(super) struct CompletionFilter {
    /// Needle that starts a matching record's line payload.
    needle: Vec<u8>,
    /// Needle with the leading newline consumed by a matching record.
    line_prefix: Vec<u8>,
    /// Bytes held back while awaiting the rest of a candidate record.
    pending: Vec<u8>,
    /// Whether the next pending byte starts a line in the observed stream.
    at_line_start: bool,
}

impl CompletionFilter {
    /// Builds a filter for `nonce`.
    pub(super) fn new(nonce: &str) -> Self {
        let needle = format!("{COMPLETION_RECORD_PREFIX}{nonce}:").into_bytes();
        let mut line_prefix = Vec::with_capacity(needle.len() + 1);
        line_prefix.push(b'\n');
        line_prefix.extend_from_slice(&needle);
        Self {
            needle,
            line_prefix,
            pending: Vec::new(),
            at_line_start: true,
        }
    }

    /// Consumes `chunk`, returning bytes that may be displayed.
    pub(super) fn consume(&mut self, chunk: &[u8], eof: bool) -> Vec<u8> {
        self.pending.extend_from_slice(chunk);
        let mut visible = Vec::new();
        loop {
            let Some((record_start, absolute_content)) =
                find_candidate(&self.pending, &self.needle, self.at_line_start)
            else {
                self.drain_unmatched(&mut visible, eof);
                break;
            };
            if record_start > 0 {
                visible.extend(self.pending.drain(..record_start));
            }
            let content_start = absolute_content.saturating_sub(record_start);
            let tail = self.pending.get(content_start..).unwrap_or_default();
            let Some(newline) = tail.iter().position(|byte| *byte == b'\n') else {
                self.withhold_truncated(eof);
                break;
            };
            let line_end = content_start + newline + 1;
            let status = tail.get(..newline).unwrap_or_default();
            let valid = std::str::from_utf8(status)
                .ok()
                .and_then(|text| text.parse::<u16>().ok())
                .is_some_and(|value| value <= 255);
            if valid {
                self.pending.drain(..line_end);
                self.at_line_start = true;
                continue;
            }
            // Not a valid completion line: display the whole malformed line
            // including its terminating newline, then continue scanning at the
            // next line boundary so a following valid record still matches.
            visible.extend(self.pending.drain(..line_end));
            self.at_line_start = true;
        }
        visible
    }

    /// Drops an incomplete control record at end of file.
    ///
    /// A record prefix without a terminating newline at eof is truncated
    /// control output, not workload text, so it stays hidden.
    fn withhold_truncated(&mut self, eof: bool) {
        if eof {
            self.pending.clear();
        }
    }

    /// Releases bytes that cannot begin a matching completion record.
    fn drain_unmatched(&mut self, visible: &mut Vec<u8>, eof: bool) {
        if eof {
            visible.extend_from_slice(&self.pending);
            self.pending.clear();
            self.at_line_start = true;
            return;
        }
        let keep = partial_prefix_suffix(&self.pending, &self.line_prefix);
        let release = self.pending.len() - keep;
        visible.extend(self.pending.drain(..release));
        self.at_line_start = visible.last().is_some_and(|byte| *byte == b'\n')
            || (visible.is_empty() && self.at_line_start);
    }
}

/// Finds a record needle at a line boundary.
///
/// Returns the record start (including a preceding newline when one exists)
/// and the needle's offset after that start.
fn find_candidate(pending: &[u8], needle: &[u8], at_line_start: bool) -> Option<(usize, usize)> {
    let mut search_from = 0;
    loop {
        let rest = pending.get(search_from..)?;
        let relative = find_subslice(rest, needle)?;
        let position = search_from + relative;
        let line_start = position == 0 && at_line_start
            || position > 0 && pending.get(position - 1) == Some(&b'\n');
        if line_start {
            let record_start = if position == 0 { 0 } else { position - 1 };
            return Some((record_start, position + needle.len()));
        }
        search_from = position + 1;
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
