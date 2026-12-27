//! Typed data returned by the `mriya recover` workflow.
//!
//! The recovery engine records what happened to each journal as typed values:
//! a [`ReplayStep`] for the command's exit policy, a [`Settlement`] for the
//! journal's disposition, and [`RecoveryEvent`] values for every operator
//! diagnostic. Rendering and writing those diagnostics belongs to
//! [`crate::presentation::recovery`], so this module carries only facts.

use camino::Utf8PathBuf;

use crate::{
    cancel::Signal,
    cleanup::{CleanupFailure, CleanupReport},
    ownership::{AllocationTag, LedgerError, ResourceLedger},
};

/// A configured volume preserved only in memory because promotion failed.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PromotionWarning {
    /// Configured cache volume that could not be promoted durably.
    pub volume_id: String,
    /// Failure raised while persisting the promotion.
    pub error: LedgerError,
}

/// Why a recovery resolution was refused.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ResolutionFailure {
    /// Recording the operator's unproven-root resolution failed.
    UnprovenRoot {
        /// Persistence failure detail.
        detail: String,
    },
    /// Recording the operator's unaccounted-address resolution failed.
    UnaccountedAddress {
        /// Persistence failure detail.
        detail: String,
    },
}

/// A contradictory operator resolution for one allocation tag.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum OverrideConflict {
    /// More than one unproven-root resolution named the same tag.
    DuplicateUnprovenRoot {
        /// Allocation tag that appeared more than once.
        tag: String,
    },
    /// A removal statement conflicted with another resolution for the same tag.
    DuplicateUnaccountedAddress {
        /// Allocation tag that appeared more than once.
        tag: String,
    },
}

/// Why a journal remains after replay.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum KeptReason {
    /// The journal claim could not be taken.
    ClaimFailed {
        /// Failure detail.
        detail: String,
    },
    /// The migration fence could not be verified before replay.
    FenceUnverified {
        /// Failure detail.
        detail: String,
    },
    /// The owning process could not be identified without `--force`.
    Ownerless,
    /// The journal could not be read.
    JournalReadFailed {
        /// Journal path that failed to load.
        path: Utf8PathBuf,
        /// Failure detail.
        detail: String,
    },
    /// The journal could not be opened.
    JournalOpenFailed {
        /// Failure detail.
        detail: String,
    },
    /// The journal could not be re-persisted.
    JournalRepersistFailed {
        /// Failure detail.
        detail: String,
    },
    /// An operator resolution was refused.
    ResolutionRefused(ResolutionFailure),
    /// Cleanup could not verify every resource.
    CleanupUnverified,
    /// A retained volume identifier is absent from configuration.
    UnconfiguredRetainedVolume {
        /// Retained volume identifiers missing from configuration.
        volumes: Vec<String>,
    },
    /// The effective configuration could not be read.
    ConfigurationUnreadable {
        /// Failure detail.
        detail: String,
    },
    /// An allocation outcome is still unknown.
    UnknownOutcome,
    /// Resolving an unknown outcome could not be written.
    UnknownOutcomeResolutionFailed {
        /// Failure detail.
        detail: String,
    },
    /// The resolved outcome could not be written.
    OutcomeResolutionFailed {
        /// Failure detail.
        detail: String,
    },
    /// The journal could not be removed.
    JournalRemovalFailed {
        /// Failure detail.
        detail: String,
    },
    /// A retained volume's promotion could not be written.
    RetentionUnwritable,
}

/// Outcome of settling one verified journal.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Settlement {
    /// The journal was removed.
    Settled,
    /// The journal stays for the stated reason.
    Kept(KeptReason),
}

impl Settlement {
    /// Returns the retained volumes missing from configuration when that is
    /// what keeps the journal.
    #[must_use]
    pub fn unconfigured_volumes(&self) -> Option<&[String]> {
        match self {
            Self::Kept(KeptReason::UnconfiguredRetainedVolume { volumes }) => {
                (!volumes.is_empty()).then_some(volumes.as_slice())
            }
            _ => None,
        }
    }
}

/// Outcome of replaying one journal.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ReplayStep {
    /// The journal was replayed and removed.
    Settled,
    /// The journal was skipped because another process owns it.
    Skipped,
    /// The journal remains, with the reason it must stay.
    Kept(KeptReason),
    /// A signal stopped the replay.
    Interrupted(Signal),
}

/// Operator-visible diagnostic produced while replaying journals.
#[derive(Clone, Debug)]
pub enum RecoveryEvent {
    /// The store holds no journals.
    NoJournals {
        /// Journal store root that was searched.
        root: Utf8PathBuf,
    },
    /// Another recovery holds the journal's claim.
    SkippedClaim {
        /// Journal path whose claim is held elsewhere.
        path: Utf8PathBuf,
    },
    /// The journal's owning run is still alive.
    SkippedLive {
        /// Journal path whose owning run is alive.
        path: Utf8PathBuf,
    },
    /// The journal's owner could not be identified.
    OwnerlessDiagnostic {
        /// Journal path kept without `--force`.
        path: Utf8PathBuf,
    },
    /// A signal stopped the command before replaying a journal.
    StoppedBefore {
        /// Signal that requested the stop.
        signal: Signal,
        /// Journal path that was not replayed.
        path: Utf8PathBuf,
    },
    /// A signal interrupted replay after cleanup started.
    InterruptedWhileReplaying {
        /// Signal that interrupted replay.
        signal: Signal,
        /// Journal path that remains.
        path: Utf8PathBuf,
    },
    /// A configured volume could not be promoted durably.
    PromotionWarning(PromotionWarning),
    /// Ownership-aware cleanup could not verify its postconditions.
    CleanupFailed {
        /// Allocation tag of the replayed journal.
        tag: AllocationTag,
        /// Causes of the unverified cleanup.
        failure: CleanupFailure,
    },
    /// Verified cleanup removed or preserved resources.
    Recovered {
        /// Allocation tag of the replayed journal.
        tag: AllocationTag,
        /// Resources the verified cleanup removed or preserved.
        report: CleanupReport,
        /// Ledger dispositions recorded for the preserved resources.
        ledger: ResourceLedger,
    },
    /// Retained volumes are still missing from configuration.
    UnconfiguredVolumes {
        /// Retained volume identifiers missing from configuration.
        volumes: Vec<String>,
    },
    /// The journal remains with the stated reason.
    JournalKept {
        /// Journal path that remains in the store.
        path: Utf8PathBuf,
        /// Why the journal must stay.
        reason: KeptReason,
    },
}

/// Typed result of one `mriya recover` invocation.
#[derive(Clone, Debug)]
pub struct RecoveryReport {
    /// Operator-visible diagnostics in the order they occurred.
    pub events: Vec<RecoveryEvent>,
    /// Per-journal outcomes used to derive the process exit status.
    pub outcomes: Vec<ReplayStep>,
}

/// Pending-journal notice returned to `run` and `init`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PendingJournals {
    /// Number of journals left by earlier runs.
    pub count: usize,
    /// Journal store root that holds them.
    pub root: Utf8PathBuf,
}
