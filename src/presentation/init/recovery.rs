//! Recovery-reason wording for init outcomes.
//!
//! Renders each typed [`InitRecovery`] variant into the operator instruction
//! it describes, naming the recovery command and configuration key in one
//! place.

use super::{VOLUME_ENV_VAR, VOLUME_KEY};
use crate::init::InitRecovery;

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
/// use mriya::{init::InitRecovery, presentation::init::render_init_recovery};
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
        InitRecovery::JournalKeptStillRecordsOwned { journal } => format!(
            concat!(
                "the journal{note} may still record the volume as owned; it is kept because ",
                "helper cleanup did not finish, so it is the only durable record of those ",
                "helpers; run `mriya recover` to finish them (recovery preserves the formatted ",
                "volume named by the format marker)"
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
pub(super) fn location(journal: Option<&crate::ownership::JournalRef>) -> String {
    journal.map_or_else(String::new, |reference| format!(" at {reference}"))
}

/// Renders the journal reference as ` at <reference>`, naming an unknown path
/// when none is available.
fn location_or_unknown(journal: Option<&crate::ownership::JournalRef>) -> String {
    journal.map_or_else(
        || String::from(" (unknown path)"),
        |reference| format!(" {reference}"),
    )
}

/// Renders the journal reference as ` (journal: <reference>)` for a clause
/// that names it separately.
fn journal_suffix(journal: Option<&crate::ownership::JournalRef>) -> String {
    journal.map_or_else(String::new, |reference| format!(" (journal: {reference})"))
}
