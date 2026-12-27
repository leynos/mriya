//! Verified workload completion over SSH.
//!
//! OpenSSH returns status 255 for its own failures and also forwards a
//! workload's exit status verbatim, so status 255 alone cannot say whether the
//! workload ran. Every workload is therefore wrapped in a child shell that
//! writes one completion record after the workload exits. A result is trusted
//! only when SSH itself succeeded, exactly one record matches the per-call
//! nonce, and the record carries a valid status.

use uuid::Uuid;

use super::{
    RemoteCommandOutput,
    remote_command::{COMPLETION_RECORD_PREFIX, build_completion_wrapper},
};
use crate::{run_control::StopReason, sync::SyncError};

/// Generates a fresh nonce identifying one workload invocation.
pub(crate) fn new_nonce() -> String { Uuid::new_v4().simple().to_string() }

/// Exit status OpenSSH reserves for transport failures.
const SSH_TRANSPORT_FAILURE: i32 = 255;

/// Outcome of reading a workload's completion record.
#[derive(Debug, Eq, PartialEq)]
struct CompletionRecord {
    /// Workload exit status reported by the wrapper.
    status: i32,
    /// Standard error with the matching control record removed.
    stderr: String,
}

/// Builds the remote command for one workload invocation.
///
/// `wrapped_command` is the complete payload including any working-directory
/// change and cache routing preamble. `nonce` identifies this invocation's
/// completion record.
pub(crate) fn wrap_workload(wrapped_command: &str, nonce: &str) -> String {
    build_completion_wrapper(wrapped_command, nonce)
}

/// Converts a raw SSH result into a verified workload result.
///
/// Returns [`SyncError::Transport`] when SSH or the wrapper did not deliver a
/// trustworthy result, and never fabricates a workload status from a missing,
/// duplicate, or malformed completion record.
pub(crate) fn verify_completion(
    output: RemoteCommandOutput,
    nonce: &str,
) -> Result<RemoteCommandOutput, SyncError> {
    match output.exit_code {
        Some(0) => {}
        Some(SSH_TRANSPORT_FAILURE) => {
            return Err(SyncError::Transport {
                message: format!(
                    "SSH transport failure while running the workload (status 255): {}",
                    display_stderr(&output.stderr)
                ),
            });
        }
        None => {
            return Err(SyncError::Transport {
                message: format!(
                    "SSH transport failure while running the workload (no exit status): {}",
                    display_stderr(&output.stderr)
                ),
            });
        }
        Some(status) => {
            return Err(SyncError::Transport {
                message: format!(
                    "the workload completion record could not be delivered \
                     (wrapper exited with status {status}): {}",
                    display_stderr(&output.stderr)
                ),
            });
        }
    }

    let record = parse_record(&output.stderr, nonce)?;
    Ok(RemoteCommandOutput {
        exit_code: Some(record.status),
        stdout: output.stdout,
        stderr: record.stderr,
    })
}

/// Returns stderr text for a diagnostic, or a placeholder when it is empty.
fn display_stderr(stderr: &str) -> &str {
    let trimmed = stderr.trim();
    if trimmed.is_empty() {
        "no stderr"
    } else {
        trimmed
    }
}

/// Extracts the single matching completion record from `stderr`.
fn parse_record(stderr: &str, nonce: &str) -> Result<CompletionRecord, SyncError> {
    let mut matched: Option<i32> = None;
    let mut cleaned = String::with_capacity(stderr.len());
    let mut malformed: Option<String> = None;

    for segment in stderr.split_inclusive('\n') {
        let line = segment.trim_end_matches(['\n', '\r']);
        let Some(rest) = line.strip_prefix(COMPLETION_RECORD_PREFIX) else {
            cleaned.push_str(segment);
            continue;
        };
        let Some((record_nonce, status_text)) = rest.split_once(':') else {
            // A prefix without a nonce separator is workload output unless the
            // nonce is somehow embedded; keep it untouched.
            cleaned.push_str(segment);
            continue;
        };
        if record_nonce != nonce {
            cleaned.push_str(segment);
            continue;
        }
        if !segment.ends_with('\n') {
            return Err(protocol_error(
                "the workload completion record was truncated without a newline",
            ));
        }
        if matched.is_some() {
            return Err(protocol_error(
                "more than one completion record matched the workload invocation",
            ));
        }
        // The wrapper separates its record from workload output with one
        // synthetic newline. Removing it together with the record preserves
        // the workload's exact stderr, including a missing final newline.
        if cleaned.ends_with('\n') {
            cleaned.pop();
        }
        match parse_status(status_text) {
            Some(status) => matched = Some(status),
            None => {
                malformed = Some(status_text.to_owned());
            }
        }
        // The matching record line is consumed whether valid or malformed.
    }

    if let Some(bad) = malformed {
        return Err(protocol_error(format!(
            "the workload completion record carried an invalid status {bad:?}"
        )));
    }

    let status = matched.ok_or_else(|| {
        protocol_error(
            "the workload completion record was missing, so the exit status could not be verified",
        )
    })?;

    Ok(CompletionRecord {
        status,
        stderr: cleaned,
    })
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

/// Returns a transport error for a locally stopped runner.
pub(crate) fn local_stop_error(program: &str, reason: StopReason) -> SyncError {
    SyncError::Cancelled {
        program: program.to_owned(),
        reason,
        stop_note: String::new(),
    }
}

#[cfg(test)]
mod tests;
