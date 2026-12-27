//! Typed notes and warnings shared by the init outcomes.
//!
//! Every outcome keeps the failure that caused it and describes what happened
//! to the new volume. The recovery part of that description is typed: an
//! [`InitRecovery`] records *why* the operator must act, and the presentation
//! layer renders that reason into the wording an operator reads. These
//! helpers decide whether the recovery journal can be removed after a verified
//! cleanup and return typed notes for the caller to render.

mod note;
mod recovery;

pub use note::{InitCancelState, InitCancellation, InitNote, InitWarning};
pub use recovery::InitRecovery;

use crate::ownership::{ClearOutcome, Disposition, ResourceKind, ResourceLedger};

/// Removes the journal after verified cleanup, noting why it was kept.
///
/// A journal that still points at a retained resource configuration does not
/// name is kept: recovery refuses to settle it, and the journal is the only
/// durable record of that resource. A volume cleanup verified deleted has no
/// retained entry, so its journal is removed as before.
///
/// # Parameters
///
/// - `ledger`: the run's ownership ledger.
/// - `configured`: the cache volume identifier configuration names, if any.
/// - `warnings`: typed notes collected for the operator.
///
/// # Returns
///
/// The typed reason the journal remains on disk, so the caller can render it.
pub(super) fn clear_journal(
    ledger: &ResourceLedger,
    configured: Option<&str>,
    warnings: &mut Vec<InitWarning>,
) -> Option<InitRecovery> {
    let unconfigured = unconfigured_retained_ids(ledger, configured);
    if ledger.journal_path().is_some() && !unconfigured.is_empty() {
        let recovery = InitRecovery::RetainedUnconfigured {
            volume_ids: unconfigured,
            journal: None,
        };
        warnings.push(InitWarning::Recovery(recovery.clone()));
        return Some(recovery);
    }
    match ledger.clear_journal() {
        Ok(ClearOutcome::Cleared) => None,
        Ok(ClearOutcome::KeptUnknownOutcome) => {
            let recovery = InitRecovery::OutcomeUnknownKept;
            warnings.push(InitWarning::Recovery(recovery.clone()));
            Some(recovery)
        }
        Err(error) => {
            let recovery = InitRecovery::JournalRemovalFailedNotice {
                message: error.message,
            };
            warnings.push(InitWarning::Recovery(recovery.clone()));
            Some(recovery)
        }
    }
}

/// Describes a recovery journal left behind after cleanup, if one remains.
///
/// The same unconfigured-retained rule as [`clear_journal`] applies: a journal
/// pointing at a retained volume configuration does not name is kept.
pub(super) fn journal_residue(
    ledger: &ResourceLedger,
    configured: Option<&str>,
) -> Option<InitRecovery> {
    let unconfigured = unconfigured_retained_ids(ledger, configured);
    if let Some(journal) = ledger.journal_path()
        && !unconfigured.is_empty()
    {
        return Some(InitRecovery::RetainedUnconfigured {
            volume_ids: unconfigured,
            journal: Some(journal),
        });
    }
    match ledger.clear_journal() {
        Ok(ClearOutcome::Cleared) => None,
        Ok(ClearOutcome::KeptUnknownOutcome) => Some(InitRecovery::OutcomeUnknownResidue {
            journal: ledger.journal_path(),
        }),
        Err(error) => Some(InitRecovery::JournalRemovalFailedResidue {
            journal: ledger.journal_path(),
            message: error.message,
        }),
    }
}

/// Returns the retained resource identifiers configuration does not name.
///
/// This mirrors recovery's settlement rule: a journal is not settled while a
/// retained resource's identifier is absent from configuration, so init must
/// not remove the journal before then.
fn unconfigured_retained_ids(ledger: &ResourceLedger, configured: Option<&str>) -> Vec<String> {
    ledger
        .entries_with(Disposition::Retained)
        .into_iter()
        .map(|entry| entry.resource.id().to_owned())
        .filter(|id| configured != Some(id.as_str()))
        .collect()
}

/// Returns the retained formatted volumes, for a cancellation's outcome note.
///
/// A cancellation after the format marker was set promotes the
/// formatted-or-possibly-formatted volume to `Retained` before cleanup, so the
/// operator needs its identifier to configure the surviving cache. An empty
/// list keeps the message unchanged when no volume was retained.
pub(super) fn retained_volume_recovery(ledger: &ResourceLedger) -> InitRecovery {
    let retained = ledger
        .entries_with(Disposition::Retained)
        .into_iter()
        .filter(|entry| entry.resource.kind() == ResourceKind::InstanceVolume)
        .map(|entry| entry.resource.id().to_owned())
        .collect::<Vec<_>>();
    InitRecovery::RetainedBecauseFormatted {
        volume_ids: retained,
    }
}

/// Builds the typed recovery reason for an interrupted cleanup.
///
/// `retained_volume` names the volume this run preserved, when one exists: the
/// operator must configure it before recovery can settle the journal.
pub(super) fn interrupted_recovery(
    ledger: &ResourceLedger,
    retained_volume: Option<&str>,
) -> InitRecovery {
    InitRecovery::CleanupInterrupted {
        retained_volume: retained_volume.map(str::to_owned),
        journal: ledger.journal_path(),
    }
}

/// Builds the typed recovery reason for a ledger whose journal is still on
/// disk, or `None` for an in-memory ledger.
///
/// The variant names the journal on its own, so the sweep's interrupted state
/// clause renders the replay instruction inline exactly as before.
pub(super) fn recovery_hint(ledger: &ResourceLedger) -> Option<InitRecovery> {
    ledger
        .journal_path()
        .map(|journal| InitRecovery::CleanupInterruptedAfterSweep {
            journal: Some(journal),
        })
}

#[cfg(test)]
mod tests;
