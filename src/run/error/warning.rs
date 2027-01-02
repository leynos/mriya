//! The non-fatal warning vocabulary a run reports alongside its outcome.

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
