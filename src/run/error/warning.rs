//! Non-fatal warnings gathered before or during a run.

use super::ObservedRun;
use crate::sync::RemoteCommandOutput;

/// A non-fatal warning gathered before or during a run.
///
/// Warnings carry typed data or an opaque diagnostic string from the backend.
/// The presentation layer renders the operator-facing wording.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum RunWarning {
    /// An allocation outcome is unknown; recovery must reconcile the tag.
    UnknownOutcome {
        /// Allocation tag recorded for the run.
        tag: String,
        /// Journal reference, when the ledger has a journal.
        journal: Option<crate::ownership::JournalRef>,
    },
    /// Removing the recovery journal failed.
    JournalRemovalFailed {
        /// Human-readable removal failure.
        message: String,
    },
    /// A preserved resource was detached and left in place.
    Preserved {
        /// Resource left detached.
        resource: crate::ownership::ResourceRef,
    },
    /// A warning reported by ownership-aware cleanup.
    Cleanup(String),
    /// The cache volume could not be released before cleanup.
    CacheRelease {
        /// Mount path the unmount targeted.
        mount_path: String,
        /// Why the release failed.
        detail: String,
    },
    /// A step failed while a signal was being handled.
    StepFailedDuringSignal {
        /// Rendered failure from the racing step.
        message: String,
    },
    /// Any other warning carried as text.
    Other(String),
}

impl From<String> for RunWarning {
    fn from(message: String) -> Self { Self::Other(message) }
}

impl From<&str> for RunWarning {
    fn from(message: &str) -> Self { Self::Other(message.to_owned()) }
}

/// Renders the completion status note attached to a teardown error.
pub(crate) fn describe_completion(completed: Option<&ObservedRun>) -> String {
    completed.map_or_else(String::new, |run| {
        run.output.exit_code.map_or_else(
            || String::from(" (remote command terminated without an exit status)"),
            |code| format!(" (remote command exited with status {code})"),
        )
    })
}

/// Successful run result, including notes the CLI prints on standard error.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RunOutcome {
    /// Output of the remote command.
    pub output: RemoteCommandOutput,
    /// Non-fatal notes, such as a cache volume that could not be unmounted.
    pub warnings: Vec<RunWarning>,
}
