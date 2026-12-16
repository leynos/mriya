//! Messages and wrappers shared by the init outcomes.
//!
//! Every outcome keeps the failure that caused it and describes what happened
//! to the new volume. The recovery part of that description is typed: an
//! [`InitRecovery`] records *why* the operator must act, and
//! [`render_init_recovery`] is the single place the operator-facing wording —
//! including every mention of the replay command and the configuration key —
//! is produced. These helpers decide whether the recovery journal can be
//! removed after a verified cleanup and report the residue as a warning.

mod recovery;

pub use recovery::InitRecovery;

use crate::ownership::{ClearOutcome, Disposition, JournalRef, ResourceLedger};

/// Configuration key that holds the cache volume identifier.
pub const VOLUME_KEY: &str = "default_volume_id";
/// Environment variable that overrides the cache volume identifier.
pub const VOLUME_ENV_VAR: &str = "SCW_DEFAULT_VOLUME_ID";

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
/// - `warnings`: notes collected for the operator.
///
/// # Returns
///
/// The typed reason the journal remains on disk, so the caller can render it.
pub(super) fn clear_journal(
    ledger: &ResourceLedger,
    configured: Option<&str>,
    warnings: &mut Vec<String>,
) -> Option<InitRecovery> {
    let unconfigured = unconfigured_retained_ids(ledger, configured);
    if ledger.journal_path().is_some() && !unconfigured.is_empty() {
        let recovery = InitRecovery::RetainedUnconfigured {
            volume_ids: unconfigured,
            journal: None,
        };
        warnings.push(render_init_recovery(&recovery));
        return Some(recovery);
    }
    match ledger.clear_journal() {
        Ok(ClearOutcome::Cleared) => None,
        Ok(ClearOutcome::KeptUnknownOutcome) => {
            let recovery = InitRecovery::OutcomeUnknownKept;
            warnings.push(render_init_recovery(&recovery));
            Some(recovery)
        }
        Err(error) => {
            let recovery = InitRecovery::JournalRemovalFailedNotice {
                message: error.message,
            };
            warnings.push(render_init_recovery(&recovery));
            Some(recovery)
        }
    }
}

/// Describes a recovery journal left behind after cleanup, or an empty string.
///
/// The same unconfigured-retained rule as [`clear_journal`] applies: a journal
/// pointing at a retained volume configuration does not name is kept.
pub(super) fn journal_residue_note(ledger: &ResourceLedger, configured: Option<&str>) -> String {
    let unconfigured = unconfigured_retained_ids(ledger, configured);
    if let Some(journal) = ledger.journal_path()
        && !unconfigured.is_empty()
    {
        let recovery = InitRecovery::RetainedUnconfigured {
            volume_ids: unconfigured,
            journal: Some(journal),
        };
        return format!("; {note}", note = render_init_recovery(&recovery));
    }
    match ledger.clear_journal() {
        Ok(ClearOutcome::Cleared) => String::new(),
        Ok(ClearOutcome::KeptUnknownOutcome) => format!(
            "; {note}",
            note = render_init_recovery(&InitRecovery::OutcomeUnknownResidue {
                journal: ledger.journal_path(),
            })
        ),
        Err(error) => format!(
            "; {note}",
            note = render_init_recovery(&InitRecovery::JournalRemovalFailedResidue {
                journal: ledger.journal_path(),
                message: error.message,
            })
        ),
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

/// Describes how to configure a retained volume, including the recovery step.
pub(super) fn retained_note(volume_id: &str) -> String {
    render_init_recovery(&InitRecovery::RetainedFormatted {
        volume_id: volume_id.to_owned(),
    })
}

/// Describes every retained init volume, for a cancellation's outcome note.
///
/// A cancellation after the format marker was set promotes the
/// formatted-or-possibly-formatted volume to `Retained` before cleanup, so the
/// operator needs its identifier to configure the surviving cache. An empty
/// string keeps the message unchanged when no volume was retained.
pub(super) fn retained_volume_note(ledger: &ResourceLedger) -> String {
    let retained = ledger
        .entries_with(Disposition::Retained)
        .into_iter()
        .filter(|entry| entry.resource.kind() == crate::ownership::ResourceKind::InstanceVolume)
        .map(|entry| entry.resource.id().to_owned())
        .collect::<Vec<_>>();
    render_init_recovery(&InitRecovery::RetainedBecauseFormatted {
        volume_ids: retained,
    })
}

/// Describes a cleanup interrupted by a second signal.
///
/// `retained_volume` names the volume this run preserved, when one exists: the
/// operator must configure it before recovery can settle the journal.
pub(super) fn interrupted_note(ledger: &ResourceLedger, retained_volume: Option<&str>) -> String {
    render_init_recovery(&InitRecovery::CleanupInterrupted {
        retained_volume: retained_volume.map(str::to_owned),
        journal: ledger.journal_path(),
    })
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

/// Renders a typed init recovery reason as the instruction an operator reads.
///
/// The wording is unchanged from the text the outcome helpers used to build,
/// so existing messages and their tests keep their meaning. This is the one
/// place the replay command and the configuration key are named; the outcome
/// types carry only data.
///
/// # Parameters
///
/// - `recovery`: the typed reason a volume or journal needs attention.
///
/// # Returns
///
/// The operator-facing note for that reason.
///
/// # Examples
///
/// ```
/// use mriya::init::{InitRecovery, render_init_recovery};
///
/// let note = render_init_recovery(&InitRecovery::RetainedFormatted {
///     volume_id: String::from("vol-1"),
/// });
/// assert!(note.contains("default_volume_id"));
/// assert!(note.contains("vol-1"));
/// assert!(note.contains("mriya recover"));
/// ```
#[must_use]
pub fn render_init_recovery(recovery: &InitRecovery) -> String {
    match recovery {
        InitRecovery::RetainedFormatted { volume_id } => retained_formatted_note(volume_id),
        InitRecovery::RetainedUnconfigured {
            volume_ids,
            journal,
        } => retained_unconfigured_note(volume_ids, &journal_suffix(journal.as_ref())),
        InitRecovery::RetainedBecauseFormatted { volume_ids } => {
            retained_because_formatted_note(volume_ids)
        }
        other => render_journal_recovery(other),
    }
}

/// Renders the outcome when the help is a volume the operator must configure.
fn retained_formatted_note(volume_id: &str) -> String {
    format!(
        concat!(
            "the new volume {volume_id} is retained; configure it with ",
            "{key} = \"{volume_id}\" or {env}={volume_id}, ",
            "then run `mriya recover` to confirm it"
        ),
        volume_id = volume_id,
        key = VOLUME_KEY,
        env = VOLUME_ENV_VAR
    )
}

/// Renders the outcomes about the recovered journal itself.
fn render_journal_recovery(recovery: &InitRecovery) -> String {
    match recovery {
        InitRecovery::OutcomeUnknownKept => {
            String::from("an allocation outcome is unknown; the recovery journal is kept")
        }
        InitRecovery::OutcomeUnknownResidue { journal } => format!(
            concat!(
                "an allocation outcome is unknown, so the recovery journal{note} is kept; ",
                "run `mriya recover` to reconcile it"
            ),
            note = location(journal.as_ref())
        ),
        InitRecovery::JournalRemovalFailedNotice { message } => {
            format!("could not remove the recovery journal: {message}")
        }
        InitRecovery::JournalRemovalFailedResidue { journal, message } => format!(
            "the recovery journal{note} could not be removed: {message}",
            note = location(journal.as_ref())
        ),
        InitRecovery::CleanupInterrupted {
            retained_volume,
            journal,
        } => format!(
            "cleanup was interrupted by a second signal; {configure}run `mriya recover`{note}",
            configure = retained_volume
                .as_deref()
                .map_or_else(String::new, retained_configure_hint),
            note = journal_suffix(journal.as_ref())
        ),
        InitRecovery::CleanupInterruptedAfterSweep { journal } => format!(
            "cleanup was interrupted; run `mriya recover` to finish it{note}",
            note = journal_suffix(journal.as_ref())
        ),
        InitRecovery::JournalRemovedForRetention => {
            String::from("the journal was removed so `mriya recover` cannot delete it")
        }
        InitRecovery::JournalStillRecordsOwned { journal } => format!(
            concat!(
                "the journal{note} may still record the volume as owned; ",
                "remove it before running `mriya recover`"
            ),
            note = location_or_unknown(journal.as_ref())
        ),
        InitRecovery::JournalKeptForUnresolvedHelpers { journal } => format!(
            concat!(
                "the journal{note} is kept because helper cleanup did not finish, so it is the ",
                "only durable record of those helpers; run `mriya recover` to finish them"
            ),
            note = location_or_unknown(journal.as_ref())
        ),
        InitRecovery::KeptAfterRetention { journal } => {
            format!("run `mriya recover` to finish; the recovery journal at {journal} is kept")
        }
        InitRecovery::RetainedFormatted { .. }
        | InitRecovery::RetainedUnconfigured { .. }
        | InitRecovery::RetainedBecauseFormatted { .. } => String::new(),
    }
}

/// Renders the "configure the retained volume" hint.
fn retained_configure_hint(id: &str) -> String {
    format!(
        concat!("configure the retained volume {id} with {key} = \"{id}\" or {env}={id}; "),
        id = id,
        key = VOLUME_KEY,
        env = VOLUME_ENV_VAR
    )
}

/// Renders why the journal is kept for unconfigured retained volumes.
///
/// `location` is the journal's message suffix, empty when the surrounding
/// message names the journal separately.
fn retained_unconfigured_note(volume_ids: &[String], location: &str) -> String {
    match volume_ids {
        [] => String::new(),
        [id] => format!(
            concat!(
                "the retained volume {id} is not configured yet, so the recovery journal{location} ",
                "is kept; configure it as {key} or {env} and run `mriya recover` to confirm it"
            ),
            id = id,
            location = location,
            key = VOLUME_KEY,
            env = VOLUME_ENV_VAR
        ),
        remaining => format!(
            concat!(
                "the retained volumes {ids} are not configured yet, so the recovery journal{location} ",
                "is kept; configure one as {key} and run `mriya recover` to confirm it"
            ),
            ids = remaining.join(", "),
            location = location,
            key = VOLUME_KEY
        ),
    }
}

/// Renders the note for volumes retained because formatting may have started.
fn retained_because_formatted_note(volume_ids: &[String]) -> String {
    match volume_ids {
        [] => String::new(),
        [id] => format!(
            concat!(
                "; the volume {id} is retained because formatting may have started; configure it ",
                "with {key} = \"{id}\" or {env}={id}"
            ),
            id = id,
            key = VOLUME_KEY,
            env = VOLUME_ENV_VAR
        ),
        remaining => format!(
            concat!(
                "; the volumes {ids} are retained because formatting may have started; configure ",
                "one of them as {key}"
            ),
            ids = remaining.join(", "),
            key = VOLUME_KEY
        ),
    }
}

/// Renders the journal reference as a suffix that begins with ` at`, when one
/// is named.
fn location(journal: Option<&JournalRef>) -> String {
    journal.map_or_else(String::new, |reference| format!(" at {reference}"))
}

/// Renders the journal reference as ` at <reference>`, naming an unknown path
/// when none is available.
fn location_or_unknown(journal: Option<&JournalRef>) -> String {
    journal.map_or_else(
        || String::from(" (unknown path)"),
        |reference| format!(" {reference}"),
    )
}

/// Renders the journal reference as ` (journal: <reference>)` for a clause
/// that names it separately.
fn journal_suffix(journal: Option<&JournalRef>) -> String {
    journal.map_or_else(String::new, |reference| format!(" (journal: {reference})"))
}

#[cfg(test)]
mod tests;
