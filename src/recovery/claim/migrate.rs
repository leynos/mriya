//! Journal schema migration at the claim boundary.
//!
//! Older recovery builds accept only the original journal schema version. A new
//! recovery that claims a replayable journal first replaces the journal path
//! with a migration barrier and stores the migrated record inside it, so an
//! older recovery that already loaded the version-1 record cannot write a
//! version-1 file over that path and start cleanup beside the new claim. The
//! barrier is a directory: renaming a regular file over it fails on every
//! supported platform, and older journal listings skip directories. Forced
//! replay of an ownerless or unidentified-owner journal is migrated too,
//! because the older build also accepts `--force` and would otherwise replay it
//! after removing the fence. A live owner is never migrated.

use camino::Utf8Path;
use cap_std::fs_utf8::Dir;

use crate::recovery::{
    JOURNAL_VERSION,
    JournalError,
    JournalRecord,
    Liveness,
    MIGRATED_JOURNAL_VERSION,
    layout::{
        is_migrated_barrier,
        publish_barrier,
        rewrite_migrated_record,
        stage_migrated_record,
    },
};

/// Marks a replayable version-1 journal as claimed by a new-format recovery.
///
/// The journal is migrated when its recorded owner provably exited, and when
/// the operator's `force` flag admits an ownerless or unidentified-owner
/// journal to replay. A live owner is never migrated, because it may still be
/// writing the file and replay is refused for it even with `force`. A missing,
/// unparsable, or already-migrated journal also needs no change.
pub(super) fn migrate_journal_version(
    dir: &Dir,
    journal_name: &str,
    journal_path: &Utf8Path,
    force: bool,
) -> Result<(), JournalError> {
    let already_barrier = is_migrated_barrier(journal_path);
    let read_name = if already_barrier {
        format!("{journal_name}/record.json")
    } else {
        journal_name.to_owned()
    };
    let contents = match dir.read_to_string(read_name.as_str()) {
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
    if !should_migrate(
        record
            .owner
            .map(|owner| owner.liveness().unwrap_or(Liveness::Unidentified)),
        force,
    ) {
        return Ok(());
    }
    record.version = MIGRATED_JOURNAL_VERSION;
    let rendered = serde_json::to_string_pretty(&record).map_err(|error| JournalError::Parse {
        path: journal_path.to_path_buf(),
        message: error.to_string(),
    })?;
    if already_barrier {
        return rewrite_migrated_record(journal_path, &rendered);
    }
    let staging = stage_migrated_record(dir, journal_path, &rendered)
        .map_err(|error| JournalError::io(journal_path, &error))?;
    publish_barrier(dir, journal_path, &staging)
        .map_err(|error| JournalError::io(journal_path, &error))
}

/// Reports whether a version-1 journal may be migrated under this policy.
///
/// An exited owner is dead, so migration is always safe. A live owner may
/// still be writing the journal and is never migrated, even with `force`. An
/// ownerless or unidentified journal is migrated exactly when `force` admits
/// it to replay, so the older build cannot replay it after the fence is
/// removed.
const fn should_migrate(liveness: Option<Liveness>, force: bool) -> bool {
    match liveness {
        Some(Liveness::Exited) => true,
        Some(Liveness::Unidentified) | None => force,
        Some(Liveness::Alive) => false,
    }
}

#[cfg(test)]
mod tests {
    //! Migration policy for each owner liveness class.

    use rstest::rstest;

    use super::should_migrate;
    use crate::recovery::Liveness;

    #[rstest]
    #[case::exited(Some(Liveness::Exited), false, true)]
    #[case::exited_with_force(Some(Liveness::Exited), true, true)]
    #[case::alive(Some(Liveness::Alive), false, false)]
    #[case::alive_with_force(Some(Liveness::Alive), true, false)]
    #[case::unidentified(Some(Liveness::Unidentified), false, false)]
    #[case::unidentified_with_force(Some(Liveness::Unidentified), true, true)]
    #[case::ownerless(None, false, false)]
    #[case::ownerless_with_force(None, true, true)]
    fn migration_follows_owner_liveness_and_force(
        #[case] liveness: Option<Liveness>,
        #[case] force: bool,
        #[case] expected: bool,
    ) {
        assert_eq!(
            should_migrate(liveness, force),
            expected,
            "unexpected migration decision for {liveness:?} with force={force}"
        );
    }
}
