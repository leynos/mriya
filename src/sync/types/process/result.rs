//! Composition of a finished child's status and captured streams.
//!
//! Kept apart from spawning and waiting so the rules for keeping a stop note
//! and choosing which error is primary stay reviewable in one place.

use std::process::ExitStatus;

use super::{super::destination::CommandOutput, forwarding::CaptureOutcome};
use crate::sync::SyncError;

/// Composes the run's result from the child status and both joined streams.
///
/// A failed wait keeps its primary error and merges each forwarder's cleanup
/// note; a successful wait collects the captured output. A non-empty
/// `cancelled_stop_note` means cancellation won the spawn/registration race and
/// its group stop could not be confirmed, so a descendant may still run: the
/// call reports [`SyncError::Cancelled`] carrying that note even if the leader
/// exited, because a successful [`CommandOutput`] has no field for it.
pub(crate) fn compose_run_result(
    program: &str,
    parts: RunResultParts,
    cancelled_stop_note: String,
) -> Result<CommandOutput, SyncError> {
    let RunResultParts {
        status,
        stdout,
        stderr,
    } = parts;
    match status {
        Err(err) => {
            let with_notes =
                with_forwarder_cleanup(err, [forwarder_note(&stdout), forwarder_note(&stderr)]);
            Err(merge_stop_note(with_notes, &cancelled_stop_note))
        }
        Ok(exit_status) => match collect_output(exit_status.code(), stdout, stderr) {
            Err(err) => Err(merge_stop_note(err, &cancelled_stop_note)),
            Ok(output) if cancelled_stop_note.is_empty() => Ok(output),
            Ok(_) => Err(SyncError::Cancelled {
                program: program.to_owned(),
                stop_note: cancelled_stop_note,
            }),
        },
    }
}

/// The finished child's status and captured streams, before composition.
pub(crate) struct RunResultParts {
    /// How waiting for the child ended.
    pub(crate) status: Result<ExitStatus, SyncError>,
    /// Standard output captured by the forwarder.
    pub(crate) stdout: Result<CaptureOutcome, SyncError>,
    /// Standard error captured by the forwarder.
    pub(crate) stderr: Result<CaptureOutcome, SyncError>,
}

/// Returns the captured output, or the first forwarder error with the other
/// forwarder's cleanup warning merged in.
///
/// Both joins have already completed when this runs, so an error from one
/// stream must not discard the other stream's warning.
pub(crate) fn collect_output(
    code: Option<i32>,
    stdout: Result<CaptureOutcome, SyncError>,
    stderr: Result<CaptureOutcome, SyncError>,
) -> Result<CommandOutput, SyncError> {
    match (stdout, stderr) {
        (Ok(captured_out), Ok(captured_err)) => Ok(CommandOutput {
            code,
            stdout: captured_out.text,
            stderr: captured_err.text,
            stdout_truncated: captured_out.truncated,
            stderr_truncated: captured_err.truncated,
        }),
        (Err(err), other) => Err(with_forwarder_cleanup(err, [None, forwarder_note(&other)])),
        (Ok(_), Err(err)) => Err(with_forwarder_cleanup(err, [None, None])),
    }
}

/// Appends the forwarders' cleanup warnings to a stop error.
///
/// The child's own error stays the primary failure; a non-empty note from
/// either forwarder is merged into it, without signalling any process group.
/// Only the two stop errors carry a note field; another error keeps its own
/// diagnosis.
fn with_forwarder_cleanup(mut err: SyncError, notes: [Option<&str>; 2]) -> SyncError {
    if let Some(stop_note) = stop_note_mut(&mut err) {
        for note in notes.into_iter().flatten() {
            if should_merge_note(note, stop_note) {
                stop_note.push_str(note);
            }
        }
    }
    err
}

/// Merges a cancellation-time group-stop note into an error that can carry it.
fn merge_stop_note(mut err: SyncError, note: &str) -> SyncError {
    if let Some(stop_note) = stop_note_mut(&mut err)
        && should_merge_note(note, stop_note)
    {
        stop_note.push_str(note);
    }
    err
}

/// Returns the mutable stop note of an error that has one, if any.
const fn stop_note_mut(err: &mut SyncError) -> Option<&mut String> {
    match err {
        SyncError::DeadlineExceeded { stop_note, .. } | SyncError::Cancelled { stop_note, .. } => {
            Some(stop_note)
        }
        _ => None,
    }
}

/// Returns whether `note` adds information the diagnostic does not have yet.
fn should_merge_note(note: &str, stop_note: &str) -> bool {
    !note.is_empty() && !stop_note.contains(note)
}

/// Returns the cleanup note a detached forwarder reported, if any.
fn forwarder_note(result: &Result<CaptureOutcome, SyncError>) -> Option<&str> {
    match result {
        Err(
            SyncError::DeadlineExceeded { stop_note, .. } | SyncError::Cancelled { stop_note, .. },
        ) if !stop_note.is_empty() => Some(stop_note),
        _ => None,
    }
}
