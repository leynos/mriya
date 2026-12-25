//! Recovery of a journal whose fallback migration was interrupted.
//!
//! Fallback publication renames the version-1 journal aside before moving the
//! staged barrier into the logical `.json` path. A crash between those renames
//! leaves the logical path absent while the backup and staging artefacts
//! remain. Journal listing must still discover the logical journal, and the
//! next claim must repair the publication so replay finds its resources.

use camino::Utf8PathBuf;
use rstest::rstest;

use super::{JournalDir, journal_dir, journal_in, write_file};
use crate::{
    ownership::{AllocationScope, AllocationTag, Disposition, ResourceRef},
    recovery::{
        AmbientIdentity,
        JournalEntry,
        JournalRecord,
        ProcessIdentity,
        RecoveryJournal,
        layout::{fallback_begin, stage_migrated_record},
    },
};

/// Writes a version-1 abandoned journal holding one owned server.
fn write_version_one_with_server(journal: &RecoveryJournal) -> Result<JournalRecord, String> {
    let record = JournalRecord {
        version: 1,
        allocation: AllocationTag::generate().into(),
        scope: AllocationScope::new("fr-par-1", "project").into(),
        entries: vec![JournalEntry {
            resource: ResourceRef::server("srv-1", "fr-par-1").into(),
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

/// Holds the journal directory handle used to stage fallback publication.
struct Publication<'a> {
    /// Journal whose publication was interrupted.
    journal: &'a RecoveryJournal,
    /// Capability on the journal's parent directory.
    dir: cap_std::fs_utf8::Dir,
    /// Staging directory name created before the interruption.
    staging: String,
    /// Backup name left by the first fallback rename.
    backup: String,
}

impl<'a> Publication<'a> {
    /// Stages the barrier and performs the first fallback rename, then stops as
    /// an interrupted process would.
    fn interrupt_after_first_rename(
        journal: &'a RecoveryJournal,
        record: &JournalRecord,
    ) -> Result<Self, String> {
        let parent = journal
            .path()
            .parent()
            .ok_or_else(|| String::from("the journal path has a parent"))?;
        let dir = cap_std::fs_utf8::Dir::open_ambient_dir(parent, cap_std::ambient_authority())
            .map_err(|error| format!("the journal directory must open: {error}"))?;
        let staged = migrated_rendering(record)?;
        let staging = stage_migrated_record(&dir, journal.path(), &staged)
            .map_err(|error| format!("the migrated record must stage: {error}"))?;
        let backup = fallback_begin(&dir, journal.path())
            .map_err(|error| format!("the original journal must rename aside: {error}"))?;
        Ok(Self {
            journal,
            dir,
            staging,
            backup,
        })
    }

    /// Returns the sibling path `name` inside the journal directory.
    fn sibling(&self, name: &str) -> Result<Utf8PathBuf, String> {
        let parent = self
            .journal
            .path()
            .parent()
            .ok_or_else(|| String::from("the journal path has a parent"))?;
        Ok(parent.join(name))
    }
}

/// Asserts the logical journal is absent and both hidden artefacts remain.
fn assert_interrupted(
    journal: &RecoveryJournal,
    publication: &Publication<'_>,
) -> Result<(), String> {
    if journal.path().exists() {
        return Err(String::from(
            "an interrupted fallback publication leaves the logical path absent",
        ));
    }
    if !publication.sibling(&publication.staging)?.is_dir() {
        return Err(String::from("the staged barrier must remain"));
    }
    if !publication.sibling(&publication.backup)?.is_file() {
        return Err(String::from("the renamed-aside backup must remain"));
    }
    Ok(())
}

/// Asserts the library discovered the logical journal exactly once.
fn assert_discovered(journal_dir: &JournalDir, journal: &RecoveryJournal) -> Result<(), String> {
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
            "the interrupted journal must be discovered once, got {matches} in {listed:?}"
        ));
    }
    Ok(())
}

/// Asserts the repaired journal is a loadable version-2 barrier holding the
/// server record, and the hidden artefacts are gone.
fn assert_repaired(
    journal_dir: &JournalDir,
    journal: &RecoveryJournal,
    publication: &Publication<'_>,
) -> Result<(), String> {
    if !journal.path().is_dir() {
        return Err(String::from(
            "the repaired journal must be a migration barrier directory",
        ));
    }
    let record = journal_dir
        .store
        .load(journal.path())
        .map_err(|error| format!("the repaired journal must load: {error}"))?;
    if record.version != 2 {
        return Err(format!(
            "the repaired journal must load version 2, got {}",
            record.version
        ));
    }
    let has_server = record.entries.iter().any(|entry| {
        let reference: ResourceRef = entry.resource.clone().into();
        reference.id() == "srv-1"
    });
    if !has_server {
        return Err(String::from(
            "the repaired journal must still record its owned server",
        ));
    }
    if publication.sibling(&publication.staging)?.exists()
        || publication.sibling(&publication.backup)?.exists()
    {
        return Err(String::from(
            "repair must remove the staging and backup artefacts",
        ));
    }
    let parent = journal
        .path()
        .parent()
        .ok_or_else(|| String::from("the journal path has a parent"))?;
    let name = journal
        .path()
        .file_name()
        .ok_or_else(|| String::from("the journal path has a name"))?;
    let parent_dir = cap_std::fs_utf8::Dir::open_ambient_dir(parent, cap_std::ambient_authority())
        .map_err(|error| format!("the journal directory must open: {error}"))?;
    if parent_dir.read_to_string(name).is_ok() {
        return Err(String::from(
            "an older build must not open the repaired barrier as a journal file",
        ));
    }
    Ok(())
}

/// Scenario: fallback publication is interrupted after renaming the original
/// journal aside, leaving the staged barrier and backup behind.
///
/// Invariant: journal listing still discovers the logical journal; the next
/// claim promotes the staged barrier before replay, so the repaired journal
/// loads version 2 with its recorded resource and no hidden artefact remains.
#[cfg(unix)]
#[rstest]
fn an_interrupted_fallback_publication_is_discovered_and_repaired(
    journal_dir: JournalDir,
) -> Result<(), String> {
    let journal = journal_in(&journal_dir)?;
    let record = write_version_one_with_server(&journal)?;
    let publication = Publication::interrupt_after_first_rename(&journal, &record)?;
    assert_interrupted(&journal, &publication)?;
    assert_discovered(&journal_dir, &journal)?;

    let claim = journal_dir
        .store
        .claim(journal.path(), &AmbientIdentity)
        .map_err(|error| error.to_string())?
        .ok_or_else(|| String::from("the repaired journal must be claimed"))?;
    assert_repaired(&journal_dir, &journal, &publication)?;
    drop(claim);
    Ok(())
}

/// Scenario: the staged barrier was lost after the original journal was
/// renamed aside, leaving only the backup at a hidden name.
///
/// Invariant: listing discovers the logical journal, and the next claim
/// restores the original version-1 file and then migrates it, so the owned
/// server survives an interrupted fallback publication that lost its staging.
#[cfg(unix)]
#[rstest]
fn a_backup_without_staging_is_restored_and_then_migrated(
    journal_dir: JournalDir,
) -> Result<(), String> {
    let journal = journal_in(&journal_dir)?;
    let record = write_version_one_with_server(&journal)?;
    let publication = Publication::interrupt_after_first_rename(&journal, &record)?;
    publication
        .dir
        .remove_dir_all(publication.staging.as_str())
        .map_err(|error| format!("the staged barrier must be removable: {error}"))?;
    if !publication.sibling(&publication.backup)?.is_file() {
        return Err(String::from("the backup must remain after losing staging"));
    }
    assert_discovered(&journal_dir, &journal)?;

    let claim = journal_dir
        .store
        .claim(journal.path(), &AmbientIdentity)
        .map_err(|error| error.to_string())?
        .ok_or_else(|| String::from("the restored journal must be claimed"))?;
    assert_repaired(&journal_dir, &journal, &publication)?;
    drop(claim);
    Ok(())
}

/// Scenario: a leftover staging artefact sits beside the original journal.
///
/// Invariant: when the logical path still exists as a plain journal, repair
/// removes the stale staging directory without moving the original file, so
/// the waiting claim migrates it normally.
#[cfg(unix)]
#[rstest]
fn a_leftover_staging_beside_the_original_is_removed_without_moving_it(
    journal_dir: JournalDir,
) -> Result<(), String> {
    let journal = journal_in(&journal_dir)?;
    let record = write_version_one_with_server(&journal)?;
    let parent = journal
        .path()
        .parent()
        .ok_or_else(|| String::from("the journal path has a parent"))?;
    let dir = cap_std::fs_utf8::Dir::open_ambient_dir(parent, cap_std::ambient_authority())
        .map_err(|error| format!("the journal directory must open: {error}"))?;
    let staged = migrated_rendering(&record)?;
    let staging = stage_migrated_record(&dir, journal.path(), &staged)
        .map_err(|error| format!("the migrated record must stage: {error}"))?;
    assert_discovered(&journal_dir, &journal)?;

    let claim = journal_dir
        .store
        .claim(journal.path(), &AmbientIdentity)
        .map_err(|error| error.to_string())?
        .ok_or_else(|| String::from("the journal must be claimed"))?;
    if parent.join(&staging).exists() {
        return Err(String::from(
            "repair must remove the stale staging directory",
        ));
    }
    if journal_dir
        .store
        .load(journal.path())
        .map_err(|error| error.to_string())?
        .version
        != 2
    {
        return Err(String::from("the claim must migrate the original journal"));
    }
    drop(claim);
    Ok(())
}
