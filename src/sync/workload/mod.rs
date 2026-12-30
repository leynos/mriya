//! Verified workload completion over SSH.
//!
//! OpenSSH returns status 255 for its own failures and also forwards a
//! workload's exit status verbatim, so status 255 alone cannot say whether the
//! workload ran. Every workload is therefore wrapped in a child shell that
//! writes one completion record after the workload exits. A result is trusted
//! only when SSH itself succeeded, exactly one record matches the per-call
//! nonce, and the record carries a valid status.

use uuid::Uuid;

use super::{RemoteCommandOutput, completion::build_completion_wrapper};
use crate::{run_control::StopReason, sync::SyncError};

mod record;

use record::{matching_record, parse_record};

/// Generates a fresh nonce identifying one workload invocation.
pub(crate) fn new_nonce() -> String { Uuid::new_v4().simple().to_string() }

/// Exit status OpenSSH reserves for transport failures.
const SSH_TRANSPORT_FAILURE: i32 = 255;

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
            let stderr = stderr_without_record(&output.stderr, nonce);
            return Err(SyncError::Transport {
                message: format!(
                    "SSH transport failure while running the workload (status 255): {}",
                    display_stderr(&stderr)
                ),
            });
        }
        None => {
            let stderr = stderr_without_record(&output.stderr, nonce);
            return Err(SyncError::Transport {
                message: format!(
                    "SSH transport failure while running the workload (no exit status): {}",
                    display_stderr(&stderr)
                ),
            });
        }
        Some(status) => {
            let stderr = stderr_without_record(&output.stderr, nonce);
            return Err(SyncError::Transport {
                message: format!(
                    concat!(
                        "the workload completion record could not be delivered ",
                        "(wrapper exited with status {status}): {detail}"
                    ),
                    status = status,
                    detail = display_stderr(&stderr)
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

/// Removes matching completion records from workload stderr for a diagnostic.
///
/// A transport failure may arrive after the wrapper wrote its record, so the
/// record is withheld from the displayed stderr while workload output stays.
fn stderr_without_record(stderr: &str, nonce: &str) -> String {
    let mut kept = String::with_capacity(stderr.len());
    for segment in stderr.split_inclusive('\n') {
        if matching_record(segment).is_some_and(|(record_nonce, _)| record_nonce == nonce) {
            if kept.ends_with('\n') {
                kept.pop();
            }
            continue;
        }
        kept.push_str(segment);
    }
    kept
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
