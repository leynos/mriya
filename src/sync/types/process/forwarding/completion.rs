//! Completion-record filter for displayed stderr bytes.
//!
//! Bytes that may begin a matching record are held until the line resolves;
//! everything else is released as soon as it cannot be part of that record.
//! A malformed record line is displayed but still ends at a line boundary, so
//! a valid record immediately after it is still found and withheld.

use crate::sync::COMPLETION_RECORD_PREFIX;

/// One chunk of stderr bytes handed to the filter for inspection.
#[derive(Clone, Copy)]
pub(super) struct StreamBytes<'a>(&'a [u8]);

impl<'a> StreamBytes<'a> {
    /// Wraps `bytes` as one delivered chunk.
    pub(super) const fn new(bytes: &'a [u8]) -> Self { Self(bytes) }

    /// Returns the number of wrapped bytes.
    const fn len(self) -> usize { self.0.len() }

    /// Returns the wrapped bytes as a slice.
    const fn as_slice(self) -> &'a [u8] { self.0 }
}

/// Whether more stderr bytes may follow the chunk being filtered.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum StreamEnd {
    /// More bytes may arrive later.
    Open,
    /// The stream has ended.
    Eof,
}

impl StreamEnd {
    /// Reports whether the stream ended with this call.
    const fn is_eof(self) -> bool { matches!(self, Self::Eof) }
}

/// Bytes that may begin a matching record, held until they resolve.
struct PendingBytes {
    /// Held bytes, oldest first.
    bytes: Vec<u8>,
    /// Whether the next held byte starts a line in the observed stream.
    at_line_start: bool,
}

impl PendingBytes {
    /// Creates an empty buffer positioned at the start of a line.
    const fn new() -> Self {
        Self {
            bytes: Vec::new(),
            at_line_start: true,
        }
    }

    /// Appends `chunk` to the held bytes.
    fn extend(&mut self, chunk: StreamBytes<'_>) { self.bytes.extend_from_slice(chunk.as_slice()); }

    /// Returns the held bytes as a slice.
    fn as_slice(&self) -> &[u8] { &self.bytes }

    /// Removes and drops every held byte.
    fn clear(&mut self) { self.bytes.clear(); }
}

/// Bytes released for display on the child's stderr.
struct DisplayedBytes(Vec<u8>);

impl DisplayedBytes {
    /// Creates an empty display buffer.
    const fn new() -> Self { Self(Vec::new()) }

    /// Consumes the buffer into the returned display bytes.
    fn into_vec(self) -> Vec<u8> { self.0 }
}

/// One candidate completion line found at a line boundary.
struct Candidate {
    /// Offset where the record starts, including a preceding newline.
    record_start: usize,
    /// Offset of the record payload after the needle.
    content_start: usize,
}

/// Needle identifying the completion record for one invocation.
struct RecordNeedle {
    /// Needle that starts a matching record's line payload.
    needle: Vec<u8>,
    /// Needle with the leading newline consumed by a matching record.
    line_prefix: Vec<u8>,
}

impl RecordNeedle {
    /// Builds the needle for `nonce`.
    fn new(nonce: &str) -> Self {
        let needle = format!("{COMPLETION_RECORD_PREFIX}{nonce}:").into_bytes();
        let mut line_prefix = Vec::with_capacity(needle.len() + 1);
        line_prefix.push(b'\n');
        line_prefix.extend_from_slice(&needle);
        Self {
            needle,
            line_prefix,
        }
    }

    /// Finds the first needle occurrence at a line boundary.
    fn find_candidate(&self, pending: &PendingBytes) -> Option<Candidate> {
        let bytes = pending.as_slice();
        let mut search_from = 0;
        loop {
            let rest = bytes.get(search_from..)?;
            let relative = self.find(StreamBytes::new(rest))?;
            let position = search_from + relative;
            let at_line_start = position == 0 && pending.at_line_start
                || position > 0 && bytes.get(position - 1) == Some(&b'\n');
            if at_line_start {
                return Some(Candidate {
                    record_start: position.saturating_sub(1),
                    content_start: position + self.needle.len(),
                });
            }
            search_from = position + 1;
        }
    }

    /// Finds the needle within `haystack`, returning its offset.
    fn find(&self, haystack: StreamBytes<'_>) -> Option<usize> {
        if self.needle.is_empty() || haystack.len() < self.needle.len() {
            return None;
        }
        haystack
            .as_slice()
            .windows(self.needle.len())
            .position(|window| window == self.needle.as_slice())
    }

    /// Returns the longest suffix of `pending` that is a prefix of the line
    /// start.
    fn partial_prefix_suffix(&self, pending: &PendingBytes) -> usize {
        let bytes = pending.as_slice();
        let pattern = self.line_prefix.as_slice();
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
}

/// Filters one invocation's completion record out of displayed stderr bytes.
pub(super) struct CompletionFilter {
    /// Needle identifying the exact record for this invocation.
    needle: RecordNeedle,
    /// Bytes held back while awaiting the rest of a candidate record.
    pending: PendingBytes,
}

impl CompletionFilter {
    /// Builds a filter for `nonce`.
    pub(super) fn new(nonce: &str) -> Self {
        Self {
            needle: RecordNeedle::new(nonce),
            pending: PendingBytes::new(),
        }
    }

    /// Consumes `chunk`, returning bytes that may be displayed.
    pub(super) fn consume(&mut self, chunk: StreamBytes<'_>, end: StreamEnd) -> Vec<u8> {
        self.pending.extend(chunk);
        let mut visible = DisplayedBytes::new();
        loop {
            let Some(candidate) = self.needle.find_candidate(&self.pending) else {
                self.drain_unmatched(&mut visible, end);
                break;
            };
            if candidate.record_start > 0 {
                visible
                    .0
                    .extend(self.pending.bytes.drain(..candidate.record_start));
            }
            let content_start = candidate
                .content_start
                .saturating_sub(candidate.record_start);
            let tail = self.pending.bytes.get(content_start..).unwrap_or_default();
            let Some(newline) = tail.iter().position(|byte| *byte == b'\n') else {
                self.withhold_truncated(end);
                break;
            };
            let line_end = content_start + newline + 1;
            let status = tail.get(..newline).unwrap_or_default();
            let valid = std::str::from_utf8(status)
                .ok()
                .and_then(|text| text.parse::<u16>().ok())
                .is_some_and(|value| value <= 255);
            if valid {
                self.pending
                    .bytes
                    .drain(..line_end)
                    .for_each(std::mem::drop);
                self.pending.at_line_start = true;
                continue;
            }
            // Not a valid completion line: display the whole malformed line
            // including its terminating newline, then continue scanning at the
            // next line boundary so a following valid record still matches.
            visible.0.extend(self.pending.bytes.drain(..line_end));
            self.pending.at_line_start = true;
        }
        visible.into_vec()
    }

    /// Drops an incomplete control record at end of file.
    ///
    /// A record prefix without a terminating newline at eof is truncated
    /// control output, not workload text, so it stays hidden.
    fn withhold_truncated(&mut self, end: StreamEnd) {
        if end.is_eof() {
            self.pending.clear();
        }
    }

    /// Releases bytes that cannot begin a matching completion record.
    fn drain_unmatched(&mut self, visible: &mut DisplayedBytes, end: StreamEnd) {
        if end.is_eof() {
            visible.0.extend_from_slice(self.pending.as_slice());
            self.pending.clear();
            self.pending.at_line_start = true;
            return;
        }
        let keep = self.needle.partial_prefix_suffix(&self.pending);
        let release = self.pending.bytes.len() - keep;
        visible.0.extend(self.pending.bytes.drain(..release));
        self.pending.at_line_start = visible.0.last().is_some_and(|byte| *byte == b'\n')
            || (visible.0.is_empty() && self.pending.at_line_start);
    }
}
