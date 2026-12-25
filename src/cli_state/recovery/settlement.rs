//! Settlement of one verified journal.
//!
//! Settlement is the only authority on whether a journal survives. It reads
//! the effective configuration fresh, requires every retained volume to be
//! recorded there, and refuses removal while an allocation outcome is unknown.
//! The command-start configuration value is deliberately absent: only a value
//! read now can prove that a retained volume is still configured.

use mriya::{
    ClearOutcome,
    Disposition,
    ResourceKind,
    ResourceLedger,
    recovery::{KeptReason, Settlement},
};

use super::{EffectiveVolumeId, JournalCleanup, Recovery};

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
            Err(detail) => {
                return Settlement::Kept(KeptReason::ConfigurationUnreadable { detail });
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
            return Settlement::Kept(KeptReason::UnconfiguredRetainedVolume {
                volumes: unconfigured,
            });
        }
        if ledger.has_unknown_outcome() {
            return match ledger.resolve_outcome() {
                Ok(()) => Settlement::Kept(KeptReason::UnknownOutcome),
                Err(error) => Settlement::Kept(KeptReason::UnknownOutcomeResolutionFailed {
                    detail: error.message,
                }),
            };
        }
        if let Err(error) = ledger.resolve_outcome() {
            return Settlement::Kept(KeptReason::OutcomeResolutionFailed {
                detail: error.message,
            });
        }
        match ledger.clear_journal() {
            Ok(ClearOutcome::Cleared) => Settlement::Settled,
            Ok(ClearOutcome::KeptUnknownOutcome) => Settlement::Kept(KeptReason::UnknownOutcome),
            Err(error) => Settlement::Kept(KeptReason::JournalRemovalFailed {
                detail: error.message,
            }),
        }
    }
}
