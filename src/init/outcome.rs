//! Messages and wrappers shared by the init outcomes.
//!
//! Every outcome keeps the failure that caused it and describes what happened
//! to the new volume. These helpers build that description, and decide whether
//! the recovery journal can be removed after a verified cleanup.

use camino::Utf8PathBuf;

use super::{InitError, InitErrorKind};
use crate::{
    cleanup::CleanupFailure,
    ownership::{ClearOutcome, Disposition, ResourceLedger},
    volume::VolumeHandle,
};

/// Configuration key that holds the cache volume identifier.
const VOLUME_KEY: &str = "default_volume_id";
/// Environment variable that overrides the cache volume identifier.
const VOLUME_ENV_VAR: &str = "SCW_DEFAULT_VOLUME_ID";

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
/// The journal path when it remains on disk, so the message can name the file
/// `mriya recover` should replay.
pub(super) fn clear_journal(
    ledger: &ResourceLedger,
    configured: Option<&str>,
    warnings: &mut Vec<String>,
) -> Option<Utf8PathBuf> {
    let unconfigured = unconfigured_retained_ids(ledger, configured);
    if let Some(journal) = ledger.journal_path()
        && !unconfigured.is_empty()
    {
        warnings.push(unconfigured_retained_note(&unconfigured, ""));
        return Some(journal);
    }
    match ledger.clear_journal() {
        Ok(ClearOutcome::Cleared) => None,
        Ok(ClearOutcome::KeptUnknownOutcome) => {
            warnings.push(String::from(
                "an allocation outcome is unknown; the recovery journal is kept",
            ));
            ledger.journal_path()
        }
        Err(error) => {
            warnings.push(format!(
                "could not remove the recovery journal: {message}",
                message = error.message
            ));
            ledger.journal_path()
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
        return format!(
            "; {note}",
            note =
                unconfigured_retained_note(&unconfigured, &journal_note(Some(journal.as_path())))
        );
    }
    match ledger.clear_journal() {
        Ok(ClearOutcome::Cleared) => String::new(),
        Ok(ClearOutcome::KeptUnknownOutcome) => format!(
            "; an allocation outcome is unknown, so the recovery journal{note} is kept; \
             run `mriya recover` to reconcile it",
            note = journal_location(ledger)
        ),
        Err(error) => format!(
            "; the recovery journal{note} could not be removed: {message}",
            note = journal_location(ledger),
            message = error.message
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

/// Renders why a journal is kept for unconfigured retained resources.
///
/// `location` is the journal's message suffix, empty when the surrounding
/// message names the journal separately.
fn unconfigured_retained_note(ids: &[String], location: &str) -> String {
    match ids {
        [] => String::new(),
        [id] => format!(
            "the retained volume {id} is not configured yet, so the recovery journal{location} is \
             kept; configure it as {VOLUME_KEY} or {VOLUME_ENV_VAR} and run `mriya recover` to \
             confirm it"
        ),
        remaining => format!(
            "the retained volumes {ids} are not configured yet, so the recovery journal{location} \
             is kept; configure one as {VOLUME_KEY} and run `mriya recover` to confirm it",
            ids = remaining.join(", ")
        ),
    }
}

/// Renders the journal's path as a message suffix, when it has one.
fn journal_location(ledger: &ResourceLedger) -> String {
    ledger
        .journal_path()
        .map_or_else(String::new, |path| format!(" at {path}"))
}

/// Wraps `primary` in the volume context `note`.
///
/// The typed primary error is kept as the wrapper's source, so a caller that
/// walks the error chain can still inspect the backend or configuration cause
/// rather than only the rendered message.
pub(super) fn after_volume<BackendError>(
    primary: InitError<BackendError>,
    volume: &VolumeHandle,
    note: String,
    cleanup: Option<CleanupFailure>,
) -> InitError<BackendError>
where
    BackendError: std::error::Error + Send + Sync + 'static,
{
    let kind = primary.kind();
    let cause = Some(Box::new(primary) as Box<dyn std::error::Error + Send + Sync>);
    InitError::AfterVolume {
        primary: cause
            .as_deref()
            .map_or_else(String::new, ToString::to_string),
        kind,
        cause,
        volume_id: volume.id.clone(),
        zone: volume.zone.clone(),
        note,
        cleanup: cleanup.map(Box::new),
    }
}

/// Wraps a failure that happened before any volume identifier was recorded.
///
/// The typed [`InitError::Volume`] is kept as the wrapper's source, exactly as
/// [`after_volume`] keeps it for a known volume, so a caller walking the error
/// chain still finds the provider cause rather than only the rendered message.
pub(super) fn after_unknown_volume<BackendError>(
    primary: BackendError,
    ledger: &ResourceLedger,
    note: String,
    cleanup: Option<CleanupFailure>,
) -> InitError<BackendError>
where
    BackendError: std::error::Error + Send + Sync + 'static,
{
    let volume_failure = InitError::Volume(primary);
    let cause = Some(Box::new(volume_failure) as Box<dyn std::error::Error + Send + Sync>);
    InitError::AfterVolume {
        primary: cause
            .as_deref()
            .map_or_else(String::new, ToString::to_string),
        kind: InitErrorKind::Volume,
        cause,
        volume_id: String::from("unknown"),
        zone: ledger.scope().zone,
        note,
        cleanup: cleanup.map(Box::new),
    }
}

/// Describes how to configure a retained volume, including the recovery step.
pub(super) fn retained_note(volume_id: &str) -> String {
    format!(
        "the new volume {volume_id} is retained; configure it with \
         {VOLUME_KEY} = \"{volume_id}\" or {VOLUME_ENV_VAR}={volume_id}, \
         then run `mriya recover` to confirm it"
    )
}

/// Describes every retained init volume, for a cancellation's outcome note.
///
/// A cancellation after the format marker was set promotes the
/// formatted-or-possibly-formatted volume to `Retained` before cleanup, so the
/// operator needs its identifier to configure the surviving cache. An empty
/// string keeps the message unchanged when no volume was retained.
pub(super) fn retained_volume_note(ledger: &ResourceLedger) -> String {
    let retained = ledger
        .entries_with(crate::ownership::Disposition::Retained)
        .into_iter()
        .filter(|entry| entry.resource.kind() == crate::ownership::ResourceKind::InstanceVolume)
        .map(|entry| entry.resource.id().to_owned())
        .collect::<Vec<_>>();
    match retained.as_slice() {
        [] => String::new(),
        [id] => format!(
            "; the volume {id} is retained because formatting may have started; configure it \
             with {VOLUME_KEY} = \"{id}\" or {VOLUME_ENV_VAR}={id}"
        ),
        remaining => format!(
            "; the volumes {ids} are retained because formatting may have started; configure one \
             of them as {VOLUME_KEY}",
            ids = remaining.join(", ")
        ),
    }
}

/// Describes a cleanup interrupted by a second signal.
///
/// `retained_volume` names the volume this run preserved, when one exists: the
/// operator must configure it before recovery can settle the journal.
pub(super) fn interrupted_note(ledger: &ResourceLedger, retained_volume: Option<&str>) -> String {
    format!(
        "cleanup was interrupted by a second signal; {configure}run `mriya recover`{note}",
        configure = retained_volume.map_or_else(String::new, |id| format!(
            "configure the retained volume {id} with {VOLUME_KEY} = \"{id}\" or \
             {VOLUME_ENV_VAR}={id}; "
        )),
        note = journal_note(ledger.journal_path().as_deref())
    )
}

/// Renders the journal path suffix for a message.
pub(super) fn journal_note(journal: Option<&camino::Utf8Path>) -> String {
    journal.map_or_else(String::new, |path| format!(" (journal: {path})"))
}

#[cfg(test)]
mod tests {
    //! Unit tests for the journal-clearance note text.

    use super::*;
    use crate::{
        init::retain::tests::ledger_with_journal,
        ownership::{Disposition, ResourceKind, ResourceRef},
    };

    /// Records `vol-1` as owned, promoting it to retained when asked.
    fn record_volume(ledger: &ResourceLedger, is_retained: bool) {
        ledger
            .record(
                ResourceRef::instance_volume("vol-1", "fr-par-1"),
                Disposition::Owned,
            )
            .expect("the journal accepts the record");
        if is_retained {
            ledger
                .promote(ResourceKind::InstanceVolume, "vol-1", Disposition::Retained)
                .expect("the recorded volume can be promoted");
        }
    }

    #[test]
    fn an_unknown_outcome_keeps_and_names_the_journal() {
        let (_temp, ledger) = ledger_with_journal();
        ledger
            .mark_outcome_unknown()
            .expect("the journal accepts the unknown outcome");
        let mut warnings = Vec::new();

        let kept = clear_journal(&ledger, None, &mut warnings);

        assert_eq!(kept, ledger.journal_path());
        assert!(
            warnings.iter().any(|warning| warning.contains("kept")),
            "the note must say the journal was kept: {warnings:?}"
        );
    }

    #[test]
    fn a_settled_outcome_removes_the_journal_without_a_note() {
        let (_temp, ledger) = ledger_with_journal();
        let mut warnings = Vec::new();

        let kept = clear_journal(&ledger, None, &mut warnings);

        assert_eq!(kept, None);
        assert!(warnings.is_empty(), "{warnings:?}");
    }

    /// A retained volume configuration does not name is the journal's only
    /// durable pointer, so the journal stays until the volume is configured.
    #[test]
    fn a_retained_volume_keeps_the_journal_until_it_is_configured() {
        let (_temp, ledger) = ledger_with_journal();
        record_volume(&ledger, true);
        let mut warnings = Vec::new();

        let kept = clear_journal(&ledger, None, &mut warnings);

        assert_eq!(kept, ledger.journal_path());
        assert!(
            warnings
                .iter()
                .any(|warning| warning.contains("vol-1") && warning.contains("not configured")),
            "the note must name the unconfigured volume: {warnings:?}"
        );
        assert!(
            ledger.journal_path().is_some_and(|path| path.exists()),
            "the journal must remain on disk while the volume is unconfigured"
        );

        let mut configured_warnings = Vec::new();
        let cleared = clear_journal(&ledger, Some("vol-1"), &mut configured_warnings);

        assert_eq!(
            cleared, None,
            "a configured volume no longer keeps the journal"
        );
        assert!(configured_warnings.is_empty(), "{configured_warnings:?}");
    }

    /// A never-formatted volume cleanup deleted leaves no retained entry, so
    /// its journal can be removed as before.
    #[test]
    fn a_verified_deletion_removes_the_journal() {
        let (_temp, ledger) = ledger_with_journal();
        record_volume(&ledger, false);

        assert!(
            journal_residue_note(&ledger, None).is_empty(),
            "a verified deletion leaves no residue"
        );

        let mut warnings = Vec::new();
        let kept = clear_journal(&ledger, None, &mut warnings);

        assert_eq!(kept, None);
        assert!(warnings.is_empty(), "{warnings:?}");
    }

    /// The journal note for later operators names the volume and the journal.
    #[test]
    fn an_unknown_outcome_residue_names_the_journal() {
        let (_temp, ledger) = ledger_with_journal();
        ledger
            .mark_outcome_unknown()
            .expect("the journal accepts the unknown outcome");

        let note = journal_residue_note(&ledger, None);

        assert!(note.contains("unknown"), "{note}");
        assert!(note.contains("journal"), "{note}");
    }

    /// An interrupted cleanup names the retained volume so the operator can
    /// configure it before replaying the journal.
    #[test]
    fn an_interrupted_cleanup_names_the_retained_volume() {
        let (_temp, ledger) = ledger_with_journal();

        let note = interrupted_note(&ledger, Some("vol-1"));

        for expected in [
            "interrupted",
            "vol-1",
            VOLUME_KEY,
            VOLUME_ENV_VAR,
            "mriya recover",
            "journal",
        ] {
            assert!(
                note.contains(expected),
                "`{expected}` must appear in: {note}"
            );
        }

        let without_volume = interrupted_note(&ledger, None);
        assert!(
            !without_volume.contains(VOLUME_KEY),
            "no volume instruction belongs in an allocation-free message: {without_volume}"
        );
    }
}
