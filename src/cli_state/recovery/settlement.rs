//! Settlement of one verified journal.
//!
//! Settlement is the only authority on whether a journal survives. It reads
//! the effective configuration fresh, requires every retained volume to be
//! recorded there, and refuses removal while an allocation outcome is unknown.
//! The command-start configuration value is deliberately absent: only a value
//! read now can prove that a retained volume is still configured.

use mriya::{ClearOutcome, Disposition, ResourceKind, ResourceLedger};

use super::{EffectiveVolumeId, JournalCleanup, Recovery, ReplayOutcome};

/// Outcome of settling one verified journal.
pub(super) enum Settlement {
    /// The journal was removed.
    Settled,
    /// The journal stays, with the reason it must remain and any retained
    /// volume still missing from configuration.
    Kept {
        /// Why the journal must stay.
        reason: String,
        /// Retained volumes whose identifiers are not configured.
        unconfigured: Vec<String>,
        /// Typed reason, for the adapter that renders the status line.
        kind: KeptReason,
    },
}

/// Why a verified journal must stay.
///
/// The domain decides the disposition; the adapter owns the wording, so a
/// change to the operator-facing sentence never touches this enum.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum KeptReason {
    /// A retained volume's identifier is not recorded in configuration.
    UnconfiguredRetainedVolume,
    /// The effective configuration could not be read.
    ConfigurationUnreadable,
    /// An allocation outcome is still unknown.
    UnknownOutcome,
    /// A retained volume's retention could not be written to the journal.
    RetentionUnwritable,
}

impl Settlement {
    /// Builds a kept outcome that names no unconfigured volume.
    pub(super) fn kept(reason: impl Into<String>, kind: KeptReason) -> Self {
        Self::Kept {
            reason: reason.into(),
            unconfigured: Vec::new(),
            kind,
        }
    }

    /// Builds a kept outcome for retained volumes missing from configuration.
    pub(super) fn kept_unconfigured(unconfigured: Vec<String>) -> Self {
        Self::Kept {
            reason: String::from("a retained volume is not recorded in configuration yet"),
            unconfigured,
            kind: KeptReason::UnconfiguredRetainedVolume,
        }
    }

    /// Builds a kept outcome for a retention that could not be written.
    pub(super) fn kept_retention_unwritable() -> Self {
        Self::kept(
            "the configured volume's retention could not be written to the journal",
            KeptReason::RetentionUnwritable,
        )
    }

    /// Returns the typed reason, if this settlement kept the journal.
    pub(super) const fn kept_reason(&self) -> Option<KeptReason> {
        match self {
            Self::Settled => None,
            Self::Kept { kind, .. } => Some(*kind),
        }
    }

    /// Converts the settlement into the replay result reported to the caller.
    pub(super) fn into_replay_outcome(self) -> ReplayOutcome {
        match self {
            Self::Settled => ReplayOutcome::Settled,
            Self::Kept { reason, .. } => ReplayOutcome::Kept(reason),
        }
    }
}

impl<B: JournalCleanup, C: EffectiveVolumeId> Recovery<'_, B, C> {
    /// Removes the journal once cleanup verified and every retained volume is
    /// recorded in configuration.
    ///
    /// An unreadable configuration keeps the journal: the value cannot be
    /// verified, and deleting a journal for a retained volume that later turns
    /// out to be unconfigured would lose the only record of the cache.
    ///
    /// An unknown allocation outcome also refuses removal for this pass. The
    /// resolved flag is persisted so a later verified replay can settle the
    /// journal; the tag has then been confirmed against the provider twice.
    pub(super) fn settle(&self, ledger: &ResourceLedger) -> Settlement {
        let configured = match self.config.effective_volume_id() {
            Ok(value) => value,
            Err(error) => {
                return Settlement::kept(
                    format!("the effective configuration could not be read: {error}"),
                    KeptReason::ConfigurationUnreadable,
                );
            }
        };
        // Only a *retained* volume must be configured before the journal can
        // go: a borrowed volume is someone else's, and its identifier will
        // never appear in this machine's configuration.
        let unconfigured = ledger
            .entries_with(Disposition::Retained)
            .into_iter()
            .filter(|entry| {
                matches!(
                    entry.resource.kind(),
                    ResourceKind::InstanceVolume | ResourceKind::BlockVolume
                )
            })
            .map(|entry| entry.resource.id().to_owned())
            .filter(|id| configured.as_deref() != Some(id.as_str()))
            .collect::<Vec<_>>();
        if !unconfigured.is_empty() {
            return Settlement::kept_unconfigured(unconfigured);
        }
        if ledger.has_unknown_outcome() {
            return match ledger.resolve_outcome() {
                Ok(()) => Settlement::kept(
                    "an allocation outcome is unknown; the journal is kept",
                    KeptReason::UnknownOutcome,
                ),
                Err(error) => Settlement::kept(
                    format!(
                        "an allocation outcome is unknown and its resolution could not be \
                         written: {message}",
                        message = error.message
                    ),
                    KeptReason::UnknownOutcome,
                ),
            };
        }
        if let Err(error) = ledger.resolve_outcome() {
            return Settlement::kept(
                format!(
                    "the resolved outcome could not be written: {message}",
                    message = error.message
                ),
                KeptReason::UnknownOutcome,
            );
        }
        match ledger.clear_journal() {
            Ok(ClearOutcome::Cleared) => Settlement::Settled,
            Ok(ClearOutcome::KeptUnknownOutcome) => Settlement::kept(
                "an allocation outcome is unknown; the journal is kept",
                KeptReason::UnknownOutcome,
            ),
            Err(error) => Settlement::kept(
                format!(
                    "the journal could not be removed: {message}",
                    message = error.message
                ),
                KeptReason::UnknownOutcome,
            ),
        }
    }
}
