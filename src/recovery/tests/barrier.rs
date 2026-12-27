//! Journal store behaviour over a migration barrier directory.
//!
//! A migrated journal is a directory at the logical `.json` path holding
//! `record.json`. The current build must list it as a journal, load and
//! rewrite its record, and remove both the record and its directory; an older
//! build must still be unable to read the logical path as a journal file.

use camino::Utf8Path;
use rstest::rstest;

use super::{
    JournalDir,
    claims::legacy_paused::write_abandoned_journal,
    journal_dir,
    journal_in,
    read_text,
    record_file,
};
use crate::{
    ownership::{Disposition, ResourceLedger, ResourceRef},
    recovery::{AmbientIdentity, RecoveryJournal},
};

/// Claims `journal`, turning it into a migration barrier for the test.
#[cfg(unix)]
fn claim_migrated(
    journal_dir: &JournalDir,
    journal: &RecoveryJournal,
) -> Result<crate::recovery::JournalClaim, String> {
    journal_dir
        .store
        .claim(journal.path(), &AmbientIdentity)
        .map_err(|error| error.to_string())?
        .ok_or_else(|| String::from("the recovery claim must be taken"))
}

/// Asserts `journal.path()` is a barrier directory holding a listed, loadable
/// version-2 record.
#[cfg(unix)]
fn assert_barrier_shape(journal_dir: &JournalDir, journal: &RecoveryJournal) -> Result<(), String> {
    if !journal.path().is_dir() {
        return Err(String::from(
            "the claimed journal path must be a migration barrier directory",
        ));
    }
    let record_path = record_file(journal.path());
    if record_path == journal.path() || !record_path.is_file() {
        return Err(String::from(
            "the migration barrier must hold a record.json file",
        ));
    }
    let listed = journal_dir
        .store
        .journals()
        .map_err(|error| error.to_string())?;
    if !listed.iter().any(|path| path == journal.path()) {
        return Err(String::from(
            "a migration barrier must be listed as a journal",
        ));
    }
    let loaded = journal_dir
        .store
        .load(journal.path())
        .map_err(|error| format!("the migrated journal must load: {error}"))?;
    if loaded.version != 2 {
        return Err(format!(
            "the migrated journal must load version 2, got {}",
            loaded.version
        ));
    }
    Ok(())
}

/// Asserts an older build, which opens the logical path as a regular file,
/// cannot read the barrier directory.
#[cfg(unix)]
fn assert_older_reader_blocked(path: &Utf8Path) -> Result<(), String> {
    let parent = path
        .parent()
        .ok_or_else(|| String::from("the journal path has a parent"))?;
    let name = path
        .file_name()
        .ok_or_else(|| String::from("the journal path has a name"))?;
    let parent_dir = cap_std::fs_utf8::Dir::open_ambient_dir(parent, cap_std::ambient_authority())
        .map_err(|error| format!("the journal directory must open: {error}"))?;
    if parent_dir.read_to_string(name).is_ok() {
        return Err(String::from(
            "an older reader must not open a barrier directory as a journal",
        ));
    }
    Ok(())
}

/// Rewrites the migrated ledger and asserts the barrier, version, entry, and
/// record text all survive.
#[cfg(unix)]
fn assert_rewrite_stays_in_barrier(
    journal_dir: &JournalDir,
    journal: &RecoveryJournal,
) -> Result<(), String> {
    let (record, sink) = journal_dir
        .store
        .open(journal.path(), &AmbientIdentity)
        .map_err(|error| format!("the migrated journal must open: {error}"))?;
    let ledger: ResourceLedger = record
        .restore_ledger(sink)
        .map_err(|error| format!("the migrated journal must restore: {error}"))?;
    ledger
        .record(
            ResourceRef::instance_volume("vol-barrier", "fr-par-1"),
            Disposition::Owned,
        )
        .map_err(|error| format!("the ledger must persist inside the barrier: {error}"))?;
    if !journal.path().is_dir() {
        return Err(String::from(
            "rewriting a migrated journal must keep its barrier directory",
        ));
    }
    let rewritten = journal_dir
        .store
        .load(journal.path())
        .map_err(|error| format!("the rewritten journal must load: {error}"))?;
    let has_volume = rewritten.entries.iter().any(|entry| {
        let reference: ResourceRef = entry.resource.clone().into();
        reference.id() == "vol-barrier"
    });
    if rewritten.version != 2 || !has_volume {
        return Err(String::from(
            "the rewritten record must keep version 2 and its entry",
        ));
    }
    if read_text(journal.path())?.is_empty() {
        return Err(String::from("the migrated record must remain readable"));
    }
    Ok(())
}

/// Removes the migrated journal twice and asserts the barrier directory is
/// gone and removal is idempotent.
#[cfg(unix)]
fn assert_barrier_removable(journal: &RecoveryJournal) -> Result<(), String> {
    journal
        .remove()
        .map_err(|error| format!("the migrated journal must be removable: {error}"))?;
    if journal.path().exists() {
        return Err(String::from(
            "removing a migrated journal must remove its barrier directory",
        ));
    }
    journal
        .remove()
        .map_err(|error| format!("removing an absent barrier must succeed: {error}"))
}

/// Scenario: a version-1 journal is claimed by this build.
///
/// Invariant: the journal path becomes a barrier directory, the store lists,
/// loads, rewrites, and removes it, and an older reader cannot open the logical
/// path as a file.
#[cfg(unix)]
#[rstest]
fn a_migrated_barrier_is_listed_rewritten_and_removed(
    journal_dir: JournalDir,
) -> Result<(), String> {
    let journal = journal_in(&journal_dir)?;
    write_abandoned_journal(&journal)?;
    let held = claim_migrated(&journal_dir, &journal)?;
    assert_barrier_shape(&journal_dir, &journal)?;
    assert_older_reader_blocked(journal.path())?;
    assert_rewrite_stays_in_barrier(&journal_dir, &journal)?;
    drop(held);
    assert_barrier_removable(&journal)
}

/// Scenario: a directory without `record.json` sits at a journal path.
///
/// Invariant: it is not a migration barrier, so it stays out of listings and
/// fails to load like any other unreadable path.
#[cfg(unix)]
#[rstest]
fn a_plain_directory_is_not_a_migration_barrier(journal_dir: JournalDir) -> Result<(), String> {
    let journal = journal_in(&journal_dir)?;
    let parent = journal
        .path()
        .parent()
        .ok_or_else(|| String::from("the journal path has a parent"))?;
    let name = journal
        .path()
        .file_name()
        .ok_or_else(|| String::from("the journal path has a name"))?;
    let dir = cap_std::fs_utf8::Dir::open_ambient_dir(parent, cap_std::ambient_authority())
        .map_err(|error| format!("the journal directory must open: {error}"))?;
    dir.create_dir(name)
        .map_err(|error| format!("the plain directory must be created: {error}"))?;
    if journal_dir
        .store
        .journals()
        .map_err(|error| error.to_string())?
        .iter()
        .any(|path| path == journal.path())
    {
        return Err(String::from(
            "a plain directory must not be listed as a journal",
        ));
    }
    if journal_dir.store.load(journal.path()).is_ok() {
        return Err(String::from("a plain directory must fail to load"));
    }
    Ok(())
}
