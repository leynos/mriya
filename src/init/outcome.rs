//! Messages and wrappers shared by the init outcomes.
//!
//! Every outcome keeps the failure that caused it and describes what happened
//! to the new volume. These helpers build that description, and decide whether
//! the recovery journal can be removed after a verified cleanup.

use camino::Utf8PathBuf;

use super::InitError;
use crate::{
    cleanup::CleanupFailure,
    ownership::{ClearOutcome, ResourceLedger},
    volume::VolumeHandle,
};

/// Configuration key that holds the cache volume identifier.
const VOLUME_KEY: &str = "default_volume_id";
/// Environment variable that overrides the cache volume identifier.
const VOLUME_ENV_VAR: &str = "SCW_DEFAULT_VOLUME_ID";

/// Removes the journal after verified cleanup, noting a failure.
///
/// Returns the journal path when it remains on disk, so the message can name
/// the file `mriya recover` should replay.
pub(super) fn clear_journal(
    ledger: &ResourceLedger,
    warnings: &mut Vec<String>,
) -> Option<Utf8PathBuf> {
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
pub(super) fn interrupted_note(ledger: &ResourceLedger) -> String {
    format!(
        "cleanup was interrupted by a second signal; run `mriya recover`{note}",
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

    use std::sync::Arc;

    use camino::Utf8PathBuf;

    use super::*;
    use crate::{
        ownership::{AllocationScope, AllocationTag, LedgerSink},
        recovery::JournalStore,
    };

    /// Builds a ledger whose sink reports a journal path under a temporary
    /// directory.
    fn ledger_with_journal() -> (tempfile::TempDir, ResourceLedger) {
        let temp = tempfile::TempDir::new().expect("a temporary directory must be created");
        let root = Utf8PathBuf::from_path_buf(temp.path().to_path_buf())
            .expect("the temporary path must be UTF-8")
            .join("mriya")
            .join("runs");
        let store = JournalStore::at_root(root);
        let tag = AllocationTag::generate();
        let journal = store.handle(&tag);
        let sink: Arc<dyn LedgerSink> = Arc::new(journal);
        let ledger =
            ResourceLedger::with_tag(AllocationScope::new("fr-par-1", "project"), tag, Some(sink));
        (temp, ledger)
    }

    #[test]
    fn an_unknown_outcome_keeps_and_names_the_journal() {
        let (_temp, ledger) = ledger_with_journal();
        ledger.mark_outcome_unknown();
        let mut warnings = Vec::new();

        let kept = clear_journal(&ledger, &mut warnings);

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

        let kept = clear_journal(&ledger, &mut warnings);

        assert_eq!(kept, None);
        assert!(warnings.is_empty(), "{warnings:?}");
    }
}
