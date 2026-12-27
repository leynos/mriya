//! Obsolete fallback artefacts must not outlive the journal they belong to.
//!
//! Fallback publication leaves a hidden backup until it is retired, and a
//! failed deletion after retirement must not make that backup discoverable
//! again. Journal listing and repair ignore retired entries, and settlement
//! retires pending artefacts before removing the logical journal, so a later
//! recovery cannot restore an old record and replay it.

use rstest::rstest;
use uuid::Uuid;

use super::{JournalDir, journal_dir, journal_in, write_file};
use crate::{
    ownership::{AllocationScope, AllocationTag, Disposition, ResourceRef},
    recovery::{
        AmbientIdentity,
        JournalEntry,
        JournalRecord,
        ProcessIdentity,
        RecoveryJournal,
        layout::{fallback_begin, fallback_complete, stage_migrated_record},
        migration::{ArtefactKind, test_support::skip_removal},
    },
};

/// Writes a version-1 abandoned journal holding one owned server.
fn write_version_one_with_server(journal: &RecoveryJournal) -> Result<JournalRecord, String> {
    let record = JournalRecord {
        version: 1,
        allocation: AllocationTag::generate().into(),
        scope: AllocationScope::new("fr-par-1", "project").into(),
        entries: vec![JournalEntry {
            resource: ResourceRef::server("srv-old", "fr-par-1").into(),
            disposition: Disposition::Owned.into(),
        }],
        outcome_unknown: false,
        pending_create: None,
        format_pending: false,
        format_pending_volume: None,
        reported_root_id: None,
        attachment_uncertain: None,
        root_unproven: false,
        public_addresses_unaccounted: false,
        unaccounted_public_addresses: Vec::new(),
        owner: Some(ProcessIdentity {
            pid: u32::MAX,
            start_time: 0,
        }),
    };
    let rendered = serde_json::to_string_pretty(&record).map_err(|error| error.to_string())?;
    write_file(journal.path(), &rendered);
    Ok(record)
}

/// A migrated version-2 rendering of `record`.
fn migrated_rendering(record: &JournalRecord) -> Result<String, String> {
    let mut migrated = record.clone();
    migrated.version = 2;
    serde_json::to_string_pretty(&migrated).map_err(|error| error.to_string())
}

/// Returns the journal directory handle containing `journal`.
fn journal_dir_handle(journal: &RecoveryJournal) -> Result<cap_std::fs_utf8::Dir, String> {
    let parent = journal
        .path()
        .parent()
        .ok_or_else(|| String::from("the journal path has a parent"))?;
    cap_std::fs_utf8::Dir::open_ambient_dir(parent, cap_std::ambient_authority())
        .map_err(|error| format!("the journal directory must open: {error}"))
}

/// Returns the logical journal name for `journal`.
fn journal_name(journal: &RecoveryJournal) -> Result<String, String> {
    journal
        .path()
        .file_name()
        .map(str::to_owned)
        .ok_or_else(|| String::from("the journal path has a name"))
}

/// Returns the names in the journal directory.
fn entry_names(journal: &RecoveryJournal) -> Result<Vec<String>, String> {
    let dir = journal_dir_handle(journal)?;
    let mut names = Vec::new();
    for entry in dir
        .read_dir(".")
        .map_err(|error| format!("the journal directory must be readable: {error}"))?
    {
        names.push(
            entry
                .map_err(|error| format!("an entry must be readable: {error}"))?
                .file_name()
                .map_err(|error| format!("an entry name must be UTF-8: {error}"))?,
        );
    }
    names.sort();
    Ok(names)
}

/// Returns the reading of `journal` from the store, as a listing.
fn listed_once(journal_dir: &JournalDir, journal: &RecoveryJournal) -> Result<(), String> {
    let listed = journal_dir
        .store
        .journals()
        .map_err(|error| error.to_string())?;
    let matches = listed
        .iter()
        .filter(|path| path.as_path() == journal.path())
        .count();
    if matches != 1 {
        return Err(format!(
            "the journal must be listed once, got {matches} in {listed:?}"
        ));
    }
    Ok(())
}

/// Scenario: fallback publication publishes the barrier but deletion of the
/// retired old backup fails.
///
/// Invariant: the retired backup is not listed, settlement removes the logical
/// barrier, and a later claim and load cannot restore or replay the old record.
#[cfg(unix)]
#[rstest]
fn a_failed_backup_deletion_after_publication_cannot_restore_the_old_record(
    journal_dir: JournalDir,
) -> Result<(), String> {
    let journal = journal_in(&journal_dir)?;
    let record = write_version_one_with_server(&journal)?;
    let dir = journal_dir_handle(&journal)?;
    let name = journal_name(&journal)?;
    let staged = migrated_rendering(&record)?;
    let staging = stage_migrated_record(&dir, journal.path(), &staged)
        .map_err(|error| format!("the migrated record must stage: {error}"))?;
    let backup = fallback_begin(&dir, journal.path())
        .map_err(|error| format!("the original journal must rename aside: {error}"))?;
    let _skip = skip_removal(&name, ArtefactKind::Backup);
    fallback_complete(&dir, journal.path(), &staging, &backup)
        .map_err(|error| format!("fallback publication must complete: {error}"))?;
    listed_once(&journal_dir, &journal)?;

    journal_dir
        .store
        .remove(journal.path())
        .map_err(|error| format!("settlement must remove the journal: {error}"))?;
    if journal.path().exists() {
        return Err(String::from("the barrier must be removed by settlement"));
    }
    let listed = journal_dir
        .store
        .journals()
        .map_err(|error| error.to_string())?;
    if !listed.is_empty() {
        return Err(format!(
            "a retired backup must not be listed after settlement: {listed:?}"
        ));
    }
    let entries = entry_names(&journal)?;
    if !entries.iter().any(|entry| entry.contains(".retired-"))
        || entries.iter().any(|entry| entry.contains(".barrier-old-"))
    {
        return Err(format!(
            "the failed deletion must leave only a retired entry: {entries:?}"
        ));
    }
    let claim = journal_dir
        .store
        .claim(journal.path(), &AmbientIdentity)
        .map_err(|error| error.to_string())?
        .ok_or_else(|| String::from("the claim may be granted on an absent journal"))?;
    if journal.path().exists() {
        return Err(String::from(
            "no backup may be restored after settlement removed the journal",
        ));
    }
    if journal_dir.store.load(journal.path()).is_ok() {
        return Err(String::from(
            "the retired backup must not load as a journal",
        ));
    }
    drop(claim);
    Ok(())
}

/// Scenario: a leftover staging directory cannot be deleted after the
/// published barrier is retired by settlement.
///
/// Invariant: listing ignores the retired staging directory, and removing the
/// barrier leaves no journal that a later claim could restore from it.
#[cfg(unix)]
#[rstest]
fn a_failed_staging_deletion_after_publication_cannot_restore_the_old_record(
    journal_dir: JournalDir,
) -> Result<(), String> {
    let journal = journal_in(&journal_dir)?;
    let record = write_version_one_with_server(&journal)?;
    let dir = journal_dir_handle(&journal)?;
    let name = journal_name(&journal)?;
    let staged = migrated_rendering(&record)?;
    let staging = stage_migrated_record(&dir, journal.path(), &staged)
        .map_err(|error| format!("the migrated record must stage: {error}"))?;
    let backup = fallback_begin(&dir, journal.path())
        .map_err(|error| format!("the original journal must rename aside: {error}"))?;
    fallback_complete(&dir, journal.path(), &staging, &backup)
        .map_err(|error| format!("fallback publication must complete: {error}"))?;
    let stale = stage_migrated_record(&dir, journal.path(), &staged)
        .map_err(|error| format!("the stale staging must stage: {error}"))?;
    let _skip = skip_removal(&name, ArtefactKind::Staging);
    let claim = journal_dir
        .store
        .claim(journal.path(), &AmbientIdentity)
        .map_err(|error| error.to_string())?
        .ok_or_else(|| String::from("the journal must be claimed"))?;
    listed_once(&journal_dir, &journal)?;

    journal_dir
        .store
        .remove(journal.path())
        .map_err(|error| format!("settlement must remove the journal: {error}"))?;
    let listed = journal_dir
        .store
        .journals()
        .map_err(|error| error.to_string())?;
    if !listed.is_empty() {
        return Err(format!(
            "a retired staging directory must not be listed after settlement: {listed:?}"
        ));
    }
    let entries = entry_names(&journal)?;
    if !entries.iter().any(|entry| entry.contains(".retired-"))
        || entries.iter().any(|entry| entry.contains(&stale))
    {
        return Err(format!(
            "the failed deletion must leave only a retired staging entry: {entries:?}"
        ));
    }
    drop(claim);
    Ok(())
}

/// Scenario: an artefact is already retired before a later recovery starts.
///
/// Invariant: journal listing and repair ignore a `.retired-` entry even when
/// the logical path is absent, so no stale record is restored.
#[cfg(unix)]
#[rstest]
fn retired_artefacts_are_ignored_when_the_logical_path_is_absent(
    journal_dir: JournalDir,
) -> Result<(), String> {
    let journal = journal_in(&journal_dir)?;
    let record = write_version_one_with_server(&journal)?;
    let dir = journal_dir_handle(&journal)?;
    let name = journal_name(&journal)?;
    let rendered = serde_json::to_string_pretty(&record).map_err(|error| error.to_string())?;
    dir.remove_file(name.as_str())
        .map_err(|error| format!("the logical journal must be removable: {error}"))?;
    let retired = format!(".{name}.retired-{}", Uuid::new_v4().simple());
    write_file(&journal.path().with_file_name(retired.as_str()), &rendered);
    let listed = journal_dir
        .store
        .journals()
        .map_err(|error| error.to_string())?;
    if !listed.is_empty() {
        return Err(format!(
            "a retired artefact must not be listed without a logical journal: {listed:?}"
        ));
    }
    let claim = journal_dir
        .store
        .claim(journal.path(), &AmbientIdentity)
        .map_err(|error| error.to_string())?
        .ok_or_else(|| String::from("the claim may be granted on an absent journal"))?;
    if journal.path().exists() {
        return Err(String::from("repair must not restore a retired artefact"));
    }
    drop(claim);
    let _ = dir;
    Ok(())
}
