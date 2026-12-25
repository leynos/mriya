//! Manifest-safe wording for failures that quote command or provider output.
//!
//! The manifest must never carry stderr, a configured path, or provider text,
//! so these helpers turn a sync failure into a fixed category and strip the
//! teardown note that repeats a backend diagnostic. The full error still
//! reaches the CLI reporter; only the recorded text is reduced here.

use super::ObservedRun;
use crate::sync::SyncError;

/// The suffix [`crate::run::RunError::with_teardown_note`] appends.
///
/// The appended text repeats a backend error, so it is stripped before a
/// message is recorded: the manifest's own teardown note already says the
/// instance may remain.
pub(super) const TEARDOWN_NOTE_SUFFIX: &str = " (teardown also failed: ";

/// Describes a synchronization failure without command output.
///
/// The manifest must not carry stderr, which can include credentials a hook or
/// tool printed, or a configured path that is not part of the run's identity.
/// The full error remains available to the CLI's own reporter.
pub(crate) fn sync_problem(err: &SyncError) -> String {
    match err {
        SyncError::InvalidConfig { field } => format!("invalid sync configuration: {field}"),
        SyncError::HomeUnavailable { .. } => String::from(
            "cannot expand the SSH identity file: HOME is unavailable or not valid UTF-8",
        ),
        SyncError::MissingSource { path } => format!("sync source missing: {path}"),
        SyncError::Spawn { program, .. } => format!("{program} could not start"),
        SyncError::DeadlineExceeded { .. } => String::from("stopped at the declared lifetime"),
        SyncError::DeadlineUnsupported { program } => {
            format!("{program} cannot be bounded by a deadline")
        }
        SyncError::CommandFailure {
            program,
            status_text,
            ..
        } => format!("{program} exited with status {status_text}"),
    }
}

/// Removes an appended teardown note from a controlled stop message.
///
/// `with_teardown_note` formats `"<message> (teardown also failed: <source>)"`.
/// Everything from that suffix on is a backend diagnostic, so the manifest
/// keeps only the part before it.
pub(super) fn without_teardown_note(message: &str) -> String {
    message
        .split_once(TEARDOWN_NOTE_SUFFIX)
        .map_or_else(|| message.to_owned(), |(own, _)| own.to_owned())
}

/// Describes a teardown failure without provider text.
///
/// The remote exit status is safe to record; the provider's error text is not,
/// because it can carry request identifiers or credentials.
pub(super) fn teardown_manifest_message(completed: Option<&ObservedRun>) -> String {
    completed.map_or_else(
        || String::from("instance teardown failed"),
        |run| {
            run.output.exit_code.map_or_else(
                || String::from("instance teardown failed after the workload"),
                |code| {
                    format!("instance teardown failed after the workload exited with status {code}")
                },
            )
        },
    )
}

/// Describes the status a completed workload reported.
///
/// A teardown failure after a completed workload keeps the status visible even
/// though the CLI exits 1. An absent status uses the same wording as
/// `CliError::MissingExitCode`, so the two paths cannot describe the same
/// condition differently.
pub(super) fn teardown_status_note(completed: Option<&ObservedRun>) -> String {
    completed.map_or_else(String::new, |run| {
        run.output.exit_code.map_or_else(
            || String::from(" (remote command terminated without an exit status)"),
            |code| format!(" (remote command exited with status {code})"),
        )
    })
}
