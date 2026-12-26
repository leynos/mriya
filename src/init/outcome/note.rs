//! Typed notes and warnings carried by init outcomes.
//!
//! These values carry data rather than sentences. The presentation layer
//! renders them into the wording an operator reads, so the domain never
//! depends on the CLI binary name, configuration keys, or environment names.

use crate::{
    cancel::Signal,
    cleanup::CleanupFailure,
    init::{ConfigLocation, InitRecovery},
    ownership::JournalRef,
};

/// A non-fatal warning collected during init.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum InitWarning {
    /// A typed recovery reason, such as a journal kept for a retained volume.
    Recovery(InitRecovery),
    /// A diagnostic warning reported by ownership-aware cleanup.
    Cleanup(String),
    /// The allocation outcome is unknown, so the recovery journal was kept.
    OutcomeUnknownKept {
        /// Journal reference, when the ledger has a journal.
        journal: Option<JournalRef>,
    },
    /// Removing the recovery journal failed.
    JournalRemovalFailed {
        /// Journal reference, when the ledger has a journal.
        journal: Option<JournalRef>,
        /// Human-readable removal failure.
        message: String,
    },
}

/// How cleanup ended for a cancelled init workflow.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum InitCancelState {
    /// Cleanup verified its postconditions; the journal state records whether
    /// the journal was kept.
    CleanedUp {
        /// Whether a recovery journal remains on disk.
        journal_kept: bool,
    },
    /// Ownership-aware cleanup could not verify its postconditions.
    CleanupFailed(CleanupFailure),
    /// A second signal interrupted cleanup after the allocation sweep.
    Interrupted {
        /// Journal reference the message names, when one exists.
        journal: Option<JournalRef>,
    },
}

/// The typed message of a cancelled init workflow.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum InitCancellation {
    /// A signal stopped the workflow and cleanup reported its outcome.
    AfterCleanup {
        /// Signal that requested cancellation.
        signal: Signal,
        /// How cleanup ended.
        state: InitCancelState,
        /// Volumes retained because formatting may have started.
        retained: InitRecovery,
        /// Non-fatal warnings gathered during cleanup.
        warnings: Vec<InitWarning>,
    },
    /// A signal arrived during cleanup after the volume was retained.
    RetainedDuringCleanup {
        /// Signal that requested cancellation.
        signal: Signal,
        /// Identifier of the retained volume.
        volume_id: String,
        /// Where the volume identifier was recorded, or why recording failed.
        written: Result<ConfigLocation, String>,
        /// Recovery reason for a journal that remains on disk, when any.
        recovery: Option<InitRecovery>,
    },
}

/// A typed note describing what happened to a volume and its journal.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum InitNote {
    /// A single typed recovery reason.
    Recovery(InitRecovery),
    /// A retained volume whose cleanup could not verify its postconditions.
    RetainedCleanupUnverified {
        /// Identifier of the retained volume.
        volume_id: String,
        /// Failure that prevented cleanup verification.
        failure: CleanupFailure,
    },
    /// The allocation was cleaned up before any volume identifier was recorded.
    AllocationCleanedUp {
        /// Recovery residue left behind by cleanup, when any.
        residue: Option<InitRecovery>,
        /// Cleanup warnings to append to the note.
        warnings: Vec<InitWarning>,
    },
    /// Cleanup failed before any volume identifier was recorded.
    AllocationMayRemain {
        /// Failure that prevented cleanup verification.
        failure: CleanupFailure,
    },
    /// The new volume was verified deleted after a failure.
    VolumeDeleted {
        /// Identifier of the deleted volume.
        volume_id: String,
        /// Zone that held the volume.
        zone: String,
        /// Recovery residue left behind by cleanup, when any.
        residue: Option<InitRecovery>,
        /// Cleanup warnings to append to the note.
        warnings: Vec<InitWarning>,
    },
    /// The new volume was retained after cleanup verified it.
    VolumeRetained {
        /// Identifier of the retained volume.
        volume_id: String,
        /// Recovery residue left behind by cleanup, when any.
        residue: Option<InitRecovery>,
        /// Cleanup warnings to append to the note.
        warnings: Vec<InitWarning>,
    },
    /// Cleanup failed after the volume was created.
    VolumeMayRemain {
        /// Identifier of the volume that may remain.
        volume_id: String,
        /// Zone that held the volume.
        zone: String,
        /// Failure that prevented cleanup verification.
        failure: CleanupFailure,
    },
    /// Retention could not be recorded durably while helper cleanup verified.
    UnrecordedRetention {
        /// Identifier of the retained volume.
        volume_id: String,
        /// Journal reference when the journal still records the volume as
        /// owned, or `None` when the journal was removed.
        journal_still_records_owned: Option<JournalRef>,
        /// Cleanup warnings to append to the note.
        warnings: Vec<InitWarning>,
    },
    /// Retention could not be recorded and helper cleanup did not complete.
    IncompleteCleanup {
        /// Identifier of the retained volume.
        volume_id: String,
        /// Cleanup failure, or `None` when a second signal interrupted it.
        failure: Option<CleanupFailure>,
        /// Whether the journal records the volume as retained.
        journal_persisted: bool,
        /// Journal reference while the journal remains on disk.
        journal: Option<JournalRef>,
    },
}
