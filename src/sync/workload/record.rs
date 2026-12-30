//! Completion-record parsing for verified workload results.
//!
//! A wrapped workload writes exactly one completion record carrying the
//! per-invocation nonce and exit status. This module scrapes that record from
//! the workload's stderr line by line, rejects truncated, duplicate,
//! mismatched and malformed records, and strips the synthetic separator
//! newline so the workload's own stderr survives unchanged.

use super::super::completion::COMPLETION_RECORD_PREFIX;
use crate::sync::SyncError;

/// Outcome of reading a workload's completion record.
#[derive(Debug, Eq, PartialEq)]
pub(super) struct CompletionRecord {
    /// Workload exit status reported by the wrapper.
    pub(super) status: i32,
    /// Standard error with the matching control record removed.
    pub(super) stderr: String,
}

/// Extracts the single matching completion record from `stderr`.
pub(super) fn parse_record(stderr: &str, nonce: &str) -> Result<CompletionRecord, SyncError> {
    let mut parser = RecordParser::new(nonce);
    for segment in stderr.split_inclusive('\n') {
        parser.consume(segment)?;
    }
    parser.finish()
}

/// Accumulates one workload invocation's stderr while locating its record.
struct RecordParser<'a> {
    /// Nonce identifying this invocation's record.
    nonce: &'a str,
    /// Workload stderr with the matching record removed.
    cleaned: String,
    /// Valid status from the single matching record, when seen.
    matched: Option<i32>,
    /// Invalid status text from a matching record, when seen.
    malformed: Option<String>,
}

impl<'a> RecordParser<'a> {
    /// Starts an empty parser for `nonce`.
    const fn new(nonce: &'a str) -> Self {
        Self {
            nonce,
            cleaned: String::new(),
            matched: None,
            malformed: None,
        }
    }

    /// Consumes one stderr line, retaining non-record output.
    fn consume(&mut self, segment: &str) -> Result<(), SyncError> {
        let Some((record_nonce, status_text)) = matching_record(segment) else {
            self.cleaned.push_str(segment);
            return Ok(());
        };
        if record_nonce != self.nonce {
            self.cleaned.push_str(segment);
            return Ok(());
        }
        if !segment.ends_with('\n') {
            return Err(protocol_error(
                "the workload completion record was truncated without a newline",
            ));
        }
        if self.matched.is_some() {
            return Err(protocol_error(
                "more than one completion record matched the workload invocation",
            ));
        }
        // The wrapper's synthetic newline precedes the record; popping it keeps
        // the workload's exact stderr, including a missing final newline.
        if self.cleaned.ends_with('\n') {
            self.cleaned.pop();
        }
        if let Some(status) = parse_status(status_text) {
            self.matched = Some(status);
        } else {
            self.malformed = Some(status_text.to_owned());
        }
        Ok(())
    }

    /// Returns the parsed record or the protocol failure that prevented it.
    fn finish(self) -> Result<CompletionRecord, SyncError> {
        if let Some(bad) = self.malformed {
            return Err(protocol_error(format!(
                "the workload completion record carried an invalid status {bad:?}"
            )));
        }
        let status = self.matched.ok_or_else(|| {
            protocol_error(
                "the workload completion record was missing, so the exit status could not be verified",
            )
        })?;
        Ok(CompletionRecord {
            status,
            stderr: self.cleaned,
        })
    }
}

/// Returns the nonce and status text of a completion record line, if present.
pub(super) fn matching_record(segment: &str) -> Option<(&str, &str)> {
    let line = segment.trim_end_matches(['\n', '\r']);
    let rest = line.strip_prefix(COMPLETION_RECORD_PREFIX)?;
    rest.split_once(':')
}

/// Parses a shell exit status, accepting only `0..=255`.
fn parse_status(text: &str) -> Option<i32> {
    if text.is_empty() || !text.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    let value = text.parse::<u16>().ok()?;
    if value > 255 {
        return None;
    }
    Some(i32::from(value))
}

/// Builds a typed protocol failure.
fn protocol_error(message: impl Into<String>) -> SyncError {
    SyncError::Transport {
        message: format!(
            "workload completion could not be verified: {}",
            message.into()
        ),
    }
}
