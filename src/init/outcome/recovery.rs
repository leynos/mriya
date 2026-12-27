//! Typed reasons an init outcome needs the operator to finish recovery.
//!
//! A variant carries identifiers and an optional journal reference, never a
//! sentence. The wording is produced by
//! [`render_init_recovery`](crate::init::render_init_recovery), so a caller
//! that prints the outcome never depends on the domain carrying CLI text.

use crate::ownership::JournalRef;

/// Typed reason an init outcome needs the operator to finish recovery.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum InitRecovery {
    /// A formatted volume is retained; configuration must name it.
    RetainedFormatted {
        /// Identifier of the retained volume.
        volume_id: String,
    },
    /// Retained volumes configuration does not name yet keep the journal.
    RetainedUnconfigured {
        /// Identifiers of the retained volumes.
        volume_ids: Vec<String>,
        /// Journal reference the note names, when it names one.
        journal: Option<JournalRef>,
    },
    /// The allocation outcome is unknown, so the journal is kept.
    OutcomeUnknownKept,
    /// The allocation outcome is unknown, as a note that names the journal.
    OutcomeUnknownResidue {
        /// Journal reference the note names, when it names one.
        journal: Option<JournalRef>,
    },
    /// The recovery journal could not be removed, as a standalone warning.
    JournalRemovalFailedNotice {
        /// Human-readable removal failure.
        message: String,
    },
    /// The recovery journal could not be removed, as a message suffix.
    JournalRemovalFailedResidue {
        /// Journal reference the note names, when it names one.
        journal: Option<JournalRef>,
        /// Human-readable removal failure.
        message: String,
    },
    /// A second signal interrupted cleanup.
    CleanupInterrupted {
        /// Retained volume the operator must configure first, if any.
        retained_volume: Option<String>,
        /// Journal reference the note names, when it names one.
        journal: Option<JournalRef>,
    },
    /// A cancellation sweep's own cleanup was interrupted, so its state clause
    /// carries the replay instruction inline.
    CleanupInterruptedAfterSweep {
        /// Journal reference the note names, when it names one.
        journal: Option<JournalRef>,
    },
    /// Volumes are retained because formatting may have started.
    RetainedBecauseFormatted {
        /// Identifiers of the retained volumes.
        volume_ids: Vec<String>,
    },
    /// The journal was removed so recovery cannot delete a retained volume.
    JournalRemovedForRetention,
    /// The journal may still record a retained volume as owned.
    JournalStillRecordsOwned {
        /// Journal reference the note names, when it names one.
        journal: Option<JournalRef>,
    },
    /// The journal may still record the volume as owned but is kept because
    /// unresolved helpers need it, and recovery preserves a format-marked
    /// volume before replaying the journal.
    JournalKeptStillRecordsOwned {
        /// Journal reference the note names, when it names one.
        journal: Option<JournalRef>,
    },
    /// The journal is kept because helper cleanup did not finish, so it is the
    /// only durable record of the helpers that still need replaying.
    JournalKeptForUnresolvedHelpers {
        /// Journal reference the note names, when it names one.
        journal: Option<JournalRef>,
    },
    /// A journal is kept because it was not settled after the retained volume
    /// was written to configuration.
    KeptAfterRetention {
        /// Journal reference the note names.
        journal: JournalRef,
    },
}
