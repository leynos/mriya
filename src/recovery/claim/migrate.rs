//! Journal schema migration at the claim boundary.
//!
//! Older recovery builds accept only the original journal schema version. A new
//! recovery that claims an abandoned journal first rewrites it to the migrated
//! version, so an older reclaimer that resumes with a stale claim read, or an
//! older recovery that starts after the migration fence is removed, cannot load
//! the journal and replay it alongside the new claim.

use camino::Utf8Path;
use cap_std::fs_utf8::Dir;

use crate::recovery::{
    JOURNAL_VERSION,
    JournalError,
    JournalRecord,
    Liveness,
    MIGRATED_JOURNAL_VERSION,
};

/// Marks an abandoned version-1 journal as claimed by a new-format recovery.
///
/// The journal is rewritten only when its recorded owner provably exited. A
/// live or unidentified owner may still be writing the file, so migrating it
/// could overwrite a newer snapshot; those journals are left untouched for the
/// owner-permission check that follows the claim. A missing, unparsable, or
/// already-migrated journal also needs no change.
pub(super) fn migrate_journal_version(
    dir: &Dir,
    journal_name: &str,
    journal_path: &Utf8Path,
) -> Result<(), JournalError> {
    let contents = match dir.read_to_string(journal_name) {
        Ok(contents) => contents,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(JournalError::io(journal_path, &error)),
    };
    let Ok(mut record) = serde_json::from_str::<JournalRecord>(&contents) else {
        // An older build cannot load an unparsable journal either, so leaving it
        // untouched establishes the same exclusion without masking the parse
        // failure recovery reports later.
        return Ok(());
    };
    if record.version != JOURNAL_VERSION {
        return Ok(());
    }
    let owner_exited = record
        .owner
        .is_some_and(|owner| owner.liveness() == Liveness::Exited);
    if !owner_exited {
        return Ok(());
    }
    record.version = MIGRATED_JOURNAL_VERSION;
    let rendered = serde_json::to_string_pretty(&record).map_err(|error| JournalError::Parse {
        path: journal_path.to_path_buf(),
        message: error.to_string(),
    })?;
    super::super::atomic::write_atomic(journal_path, &rendered)
}
