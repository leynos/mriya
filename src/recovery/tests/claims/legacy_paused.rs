//! Paused older reclaimers are excluded by the legacy claim boundary.
//!
//! An older reclaimer may pause before or after renaming an exited-owner
//! claim. These scenarios pin that a new recovery refuses to start beside it
//! and that the migration fence prevents its replacement from displacing a
//! new claim.

use rstest::rstest;

use super::{
    super::legacy_lock_path,
    JournalDir,
    journal_dir,
    journal_in,
    legacy::{
        Refusal,
        RefusalExpectation,
        ensure_fence_body_is_unowned,
        expect_excluded_second_claim,
        expect_fence_blocks_exclusive_create,
        expect_refusal,
        read_required,
        write_stale_legacy,
    },
    lock_path,
    write_file,
};

/// Scenario: an older reclaimer read an exited-owner claim and paused before
/// renaming it; a new recovery arrives first, then the older one resumes.
///
/// Invariant: the new recovery refuses at the legacy-file boundary and starts
/// no replay. When the older reclaimer resumes and installs its claim at the
/// legacy path, another new recovery is refused too, so no second replay can
/// begin alongside the older one.
#[cfg(unix)]
#[rstest]
fn a_paused_older_reclaimer_before_rename_excludes_a_new_recovery(
    journal_dir: JournalDir,
) -> Result<(), String> {
    let journal = journal_in(&journal_dir)?;
    let legacy = legacy_lock_path(&journal)?;
    let claim = lock_path(&journal)?;
    write_stale_legacy(&legacy);

    // The older reclaimer has read the exited owner but not yet renamed it.
    expect_refusal(
        &journal_dir,
        &journal,
        RefusalExpectation {
            refusal: Refusal::Unfenced,
            legacy: &legacy,
            context: "a new recovery must refuse a paused older reclaimer's legacy claim",
        },
    )?;
    if claim.exists() {
        return Err(String::from("the new recovery must not publish a claim"));
    }

    // The older reclaimer resumes, replaces the path with its own old-format
    // claim, and holds it for its replay.
    write_file(
        &legacy,
        r#"{"owner":{"pid":4294967295,"start_time":0},"token":"resumed"}"#,
    );
    expect_refusal(
        &journal_dir,
        &journal,
        RefusalExpectation {
            refusal: Refusal::Unfenced,
            legacy: &legacy,
            context: "a new recovery must not replay beside the resumed older claim",
        },
    )?;
    if claim.exists() {
        return Err(String::from(
            "no new claim may appear while the resumed legacy claim is held",
        ));
    }
    Ok(())
}

/// Scenario: an older reclaimer renamed the exited-owner claim to a tombstone
/// and paused before creating its replacement; a new recovery publishes the
/// fence and starts replay, then the older reclaimer resumes.
///
/// Invariant: the fence is valid JSON with no owner, so the older reclaimer's
/// create fails at the existing path and its reclaim sees no exited owner.
/// The new claim remains intact and a third new recovery is excluded.
#[cfg(unix)]
#[rstest]
fn a_paused_older_reclaimer_after_rename_cannot_displace_the_new_claim(
    journal_dir: JournalDir,
) -> Result<(), String> {
    use cap_std::{ambient_authority, fs_utf8::Dir};

    let journal = journal_in(&journal_dir)?;
    let legacy = legacy_lock_path(&journal)?;
    let claim = lock_path(&journal)?;
    write_stale_legacy(&legacy);
    let parent = legacy
        .parent()
        .ok_or_else(|| String::from("the legacy path has a parent"))?;
    let legacy_name = legacy
        .file_name()
        .ok_or_else(|| String::from("the legacy path has a name"))?;
    let tombstone = format!(".{legacy_name}.stale-old");
    let dir = Dir::open_ambient_dir(parent, ambient_authority())
        .map_err(|error| format!("the claim directory must open: {error}"))?;
    dir.rename(legacy_name, &dir, tombstone.as_str())
        .map_err(|error| format!("the legacy claim must be renamed: {error}"))?;

    // The older reclaimer is now paused before creating its replacement claim.
    let held = journal_dir
        .store
        .claim(journal.path(), &crate::recovery::AmbientIdentity)
        .map_err(|error| error.to_string())?
        .ok_or_else(|| String::from("the new claim must be taken"))?;
    let fence_body = read_required(&legacy, "the fence must be readable")?;
    ensure_fence_body_is_unowned(&fence_body)?;
    if !claim.exists() {
        return Err(String::from("the authoritative new claim must exist"));
    }

    // The older reclaimer resumes: its exclusive create at the legacy path
    // finds the fence already present, and its reclaim rule sees no owner.
    expect_fence_blocks_exclusive_create(&dir, legacy_name)?;
    expect_excluded_second_claim(
        &journal_dir,
        &journal,
        "the live new claim must exclude a second new recovery",
    )?;
    let claim_before = read_required(&claim, "the new claim must be readable")?;
    let fence_still = read_required(&legacy, "the fence must remain readable")?;
    if claim_before.is_empty() || fence_still != fence_body {
        return Err(String::from(
            "the resumed older reclaimer must not remove or replace the new claim or fence",
        ));
    }
    drop(dir.remove_file(tombstone.as_str()));
    drop(held);
    Ok(())
}
