//! Forced replay of an ownerless or unidentified-owner journal.
//!
//! These scenarios pin that a forced claim migrates a version-1 journal to the
//! schema version older builds reject before the migration fence is verified,
//! so an older reclaimer that removes the fence after verification still cannot
//! load or replay the journal beside the new claim.

use rstest::rstest;

use super::{
    super::legacy_lock_path,
    JournalDir,
    journal_dir,
    journal_in,
    legacy_paused::{
        journal_version,
        legacy_build_accepts,
        verify_migrated_claim,
        write_ownerless_journal,
    },
    lock_path,
};

/// Scenario: a forced recovery replays an ownerless version-1 journal, and an
/// older reclaimer removes the migration fence after the new claim verified it.
///
/// Invariant: the forced claim migrates the journal to the version older builds
/// reject before the fence is checked. Removing the fence afterwards refuses the
/// new build's replay, and the older build still cannot load the migrated
/// journal, so no second recovery can replay it concurrently.
#[cfg(unix)]
#[rstest]
fn a_forced_ownerless_journal_is_migrated_before_its_fence_is_verified(
    journal_dir: JournalDir,
) -> Result<(), String> {
    use crate::recovery::{AmbientIdentity, JournalError};

    let journal = journal_in(&journal_dir)?;
    write_ownerless_journal(&journal)?;
    let legacy = legacy_lock_path(&journal)?;
    let claim = lock_path(&journal)?;
    let held = journal_dir
        .store
        .claim_for_replay(journal.path(), &AmbientIdentity, true)
        .map_err(|error| error.to_string())?
        .ok_or_else(|| String::from("the forced claim must be taken"))?;
    verify_migrated_claim(&journal, &claim, &legacy)?;

    held.verify_legacy_fence()
        .map_err(|error| format!("the published fence must verify: {error}"))?;

    // An older reclaimer paused before fence publication resumes and removes
    // the fence after the new claim verified it.
    let parent = legacy
        .parent()
        .ok_or_else(|| String::from("the legacy path has a parent"))?;
    let legacy_name = legacy
        .file_name()
        .ok_or_else(|| String::from("the legacy path has a name"))?;
    let dir = cap_std::fs_utf8::Dir::open_ambient_dir(parent, cap_std::ambient_authority())
        .map_err(|error| format!("the claim directory must open: {error}"))?;
    dir.remove_file(legacy_name)
        .map_err(|error| format!("the fence must be removable: {error}"))?;

    match held.verify_legacy_fence() {
        Err(JournalError::MissingLegacyFence { path }) if path == legacy => {}
        other => {
            return Err(format!(
                "a fence removed after verification must refuse replay: {other:?}"
            ));
        }
    }
    if !legacy_build_accepts(journal.path())? {
        drop(held);
        Ok(())
    } else {
        Err(String::from(
            "the older build must reject the forced ownerless journal after migration",
        ))
    }
}

/// Scenario: an ownerless version-1 journal is claimed without `--force`.
///
/// Invariant: replay is refused for it by the permission check, so the claim
/// leaves the journal at version 1 rather than rewriting a journal that will
/// not be replayed.
#[cfg(unix)]
#[rstest]
fn an_unforced_ownerless_journal_is_not_migrated(journal_dir: JournalDir) -> Result<(), String> {
    use crate::recovery::AmbientIdentity;

    let journal = journal_in(&journal_dir)?;
    write_ownerless_journal(&journal)?;
    let held = journal_dir
        .store
        .claim_for_replay(journal.path(), &AmbientIdentity, false)
        .map_err(|error| error.to_string())?
        .ok_or_else(|| String::from("the claim must be taken"))?;
    let version = journal_version(journal.path())?;
    drop(held);
    if version == 1 && legacy_build_accepts(journal.path())? {
        Ok(())
    } else {
        Err(format!(
            "an unforced ownerless journal must stay at version 1, got {version}"
        ))
    }
}
