//! Paused older reclaimers are excluded by the claim migration boundary.
//!
//! An older reclaimer may pause before or after renaming an exited-owner
//! claim. These scenarios pin that a new recovery refuses a visible legacy
//! claim, migrates the journal schema before granting a new claim, and that an
//! older reclaimer resuming with a stale read can rename the fence but cannot
//! load or replay the migrated journal beside the new claim.

use rstest::rstest;

use super::{
    super::{legacy_lock_path, record_file},
    JournalDir,
    journal_dir,
    journal_in,
    legacy::{
        Refusal,
        RefusalExpectation,
        ensure_fence_body_is_unowned,
        expect_refusal,
        read_required,
        write_stale_legacy,
    },
    lock_path,
    write_file,
};
use crate::{
    ownership::{AllocationScope, AllocationTag},
    recovery::{JournalRecord, ProcessIdentity, RecoveryJournal},
};

/// Writes a version-1 journal whose recorded owner has exited.
pub(in crate::recovery::tests) fn write_abandoned_journal(
    journal: &RecoveryJournal,
) -> Result<(), String> {
    write_version_one_journal(
        journal,
        Some(ProcessIdentity {
            pid: u32::MAX,
            start_time: 0,
        }),
    )
}

/// Writes a version-1 journal with no recorded owner.
pub(super) fn write_ownerless_journal(journal: &RecoveryJournal) -> Result<(), String> {
    write_version_one_journal(journal, None)
}

/// Writes a version-1 journal recording `owner`, if any.
fn write_version_one_journal(
    journal: &RecoveryJournal,
    owner: Option<ProcessIdentity>,
) -> Result<(), String> {
    let tag = AllocationTag::generate();
    let record = JournalRecord {
        version: 1,
        allocation: tag.into(),
        scope: AllocationScope::new("fr-par-1", "project").into(),
        entries: Vec::new(),
        outcome_unknown: false,
        pending_create: None,
        format_pending: false,
        format_pending_volume: None,
        reported_root_id: None,
        attachment_uncertain: None,
        root_unproven: false,
        public_addresses_unaccounted: false,
        unaccounted_public_addresses: Vec::new(),
        owner,
    };
    let rendered =
        serde_json::to_string(&record).map_err(|error| format!("the journal encodes: {error}"))?;
    write_file(journal.path(), &rendered);
    Ok(())
}

/// Reads the journal's schema version from disk.
pub(super) fn journal_version(journal: &camino::Utf8Path) -> Result<u32, String> {
    let record = record_file(journal);
    let contents = read_required(&record, "the journal must be readable")?;
    let value: serde_json::Value =
        serde_json::from_str(&contents).map_err(|error| format!("the journal is JSON: {error}"))?;
    value
        .get("version")
        .and_then(serde_json::Value::as_u64)
        .and_then(|version| u32::try_from(version).ok())
        .ok_or_else(|| String::from("the journal carries a version"))
}

/// Reports whether an older build, which accepts only version 1, can load it.
///
/// An older build opens the logical path as a regular file. A migration
/// barrier is a directory there, so the older build cannot load it at all.
pub(super) fn legacy_build_accepts(journal: &camino::Utf8Path) -> Result<bool, String> {
    if journal.is_dir() {
        return Ok(false);
    }
    Ok(journal_version(journal)? == 1)
}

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

/// Scenario: two older reclaimers both read an exited-owner claim. One pauses
/// after renaming it to a tombstone, the other before its rename. A new
/// recovery starts and migrates the journal, then both older reclaimers resume.
///
/// Invariant: the new claim succeeds and marks the journal with the migrated
/// schema version older builds reject. The paused reclaimer that resumes after
/// the new claim still renames the ownerless fence and removes its tombstone,
/// proving the fence is not relied on as immovable; the other creates an
/// old-format legacy claim, but neither older build can load the migrated
/// journal, so no older recovery replays beside the new claim.
#[cfg(unix)]
#[rstest]
fn two_paused_older_reclaimers_cannot_replay_beside_the_migrated_claim(
    journal_dir: JournalDir,
) -> Result<(), String> {
    use cap_std::{ambient_authority, fs_utf8::Dir};

    let journal = journal_in(&journal_dir)?;
    write_abandoned_journal(&journal)?;
    let legacy = legacy_lock_path(&journal)?;
    let claim = lock_path(&journal)?;
    write_stale_legacy(&legacy);
    let parent = legacy
        .parent()
        .ok_or_else(|| String::from("the legacy path has a parent"))?;
    let legacy_name = legacy
        .file_name()
        .ok_or_else(|| String::from("the legacy path has a name"))?;
    let dir = Dir::open_ambient_dir(parent, ambient_authority())
        .map_err(|error| format!("the claim directory must open: {error}"))?;

    // Older reclaimer A renamed the exited-owner claim and paused before
    // creating its replacement. Older reclaimer B read the same exited owner
    // and paused before its rename.
    let tombstone_a = format!(".{legacy_name}.stale-a");
    rename_in(&dir, legacy_name, tombstone_a.as_str())?;

    // The new recovery starts while A's tombstone exists and B is paused.
    let held = journal_dir
        .store
        .claim(journal.path(), &crate::recovery::AmbientIdentity)
        .map_err(|error| error.to_string())?
        .ok_or_else(|| String::from("the new claim must be taken"))?;
    verify_migrated_claim(&journal, &claim, &legacy)?;
    let fence_body = read_required(&legacy, "the fence must be readable")?;
    ensure_fence_body_is_unowned(&fence_body)?;

    // B resumes with its earlier read: it renames the ownerless fence, sees no
    // owner, creates no replacement, and removes its tombstone.
    let tombstone_b = format!(".{legacy_name}.stale-b");
    dir.rename(legacy_name, &dir, tombstone_b.as_str())
        .map_err(|error| format!("the fence must be renameable by the older reclaimer: {error}"))?;
    let displaced = read_required(
        &parent.join(&tombstone_b),
        "the displaced fence is readable",
    )?;
    ensure_fence_body_is_unowned(&displaced)?;
    dir.remove_file(tombstone_b.as_str())
        .map_err(|error| format!("the older tombstone must be removed: {error}"))?;
    if legacy.exists() {
        return Err(String::from(
            "the resumed older reclaimer should have removed the fence",
        ));
    }

    // A resumes: its exclusive create succeeds at the now-absent legacy path,
    // but the migrated journal version stops the older build from loading it.
    write_file(
        &legacy,
        r#"{"owner":{"pid":4294967295,"start_time":0},"token":"resumed-a"}"#,
    );
    if legacy_build_accepts(journal.path())? {
        return Err(String::from(
            "the resumed older reclaimer must not be able to load the migrated journal",
        ));
    }
    match journal_dir
        .store
        .claim(journal.path(), &crate::recovery::AmbientIdentity)
    {
        Err(crate::recovery::JournalError::UnfencedLegacyClaim { path }) if path == legacy => {}
        other => {
            return Err(format!(
                "an old-format legacy claim beside the new claim must be refused: {other:?}"
            ));
        }
    }
    let claim_before = read_required(&claim, "the new claim must be readable")?;
    if claim_before.is_empty() {
        return Err(String::from("the new claim must remain intact"));
    }
    // A's failed load drops its claim; a later older recovery starting at the
    // legacy path is rejected for the same migrated version.
    dir.remove_file(legacy_name)
        .map_err(|error| format!("the older claim must be removed: {error}"))?;
    write_file(
        &legacy,
        r#"{"owner":{"pid":4294967295,"start_time":0},"token":"later-c"}"#,
    );
    if legacy_build_accepts(journal.path())? {
        return Err(String::from(
            "a later older recovery must also reject the migrated journal",
        ));
    }
    journal_dir
        .store
        .load(journal.path())
        .map_err(|error| format!("the new build must still load the migrated journal: {error}"))?;
    drop(dir.remove_file(legacy_name));
    drop(dir.remove_file(tombstone_a.as_str()));
    drop(held);
    if claim.exists() {
        return Err(String::from(
            "the authoritative claim must be removed when its holder drops",
        ));
    }
    Ok(())
}

/// Scenario: the authoritative claim is held and replay checks the migration
/// fence, but an older reclaimer paused before fence publication removes the
/// fence before cleanup starts.
///
/// Invariant: the claim's fence verification refuses the missing fence, a
/// replaced fence is refused as an older claim, and the established fence is
/// accepted.
#[cfg(unix)]
#[rstest]
fn replay_refuses_a_fence_removed_or_replaced_after_the_claim(
    journal_dir: JournalDir,
) -> Result<(), String> {
    use crate::recovery::{AmbientIdentity, JournalError};

    let journal = journal_in(&journal_dir)?;
    let legacy = legacy_lock_path(&journal)?;
    let held = journal_dir
        .store
        .claim(journal.path(), &AmbientIdentity)
        .map_err(|error| error.to_string())?
        .ok_or_else(|| String::from("the claim must be taken"))?;

    held.verify_legacy_fence()
        .map_err(|error| format!("the published fence must verify: {error}"))?;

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
                "a missing fence must refuse replay before cleanup: {other:?}"
            ));
        }
    }

    write_file(
        &legacy,
        r#"{"owner":{"pid":4294967295,"start_time":0},"token":"resumed"}"#,
    );
    match held.verify_legacy_fence() {
        Err(JournalError::UnfencedLegacyClaim { path }) if path == legacy => {}
        other => {
            return Err(format!(
                "a replaced fence must refuse replay as an older claim: {other:?}"
            ));
        }
    }
    drop(held);
    Ok(())
}

/// Renames `from` to `to` inside `dir`, reporting a failure with `context`.
#[cfg(unix)]
fn rename_in(dir: &cap_std::fs_utf8::Dir, from: &str, to: &str) -> Result<(), String> {
    dir.rename(from, dir, to)
        .map_err(|error| format!("the claim rename {from} -> {to} must succeed: {error}"))
}

/// Verifies the new recovery published a migrated claim and fence.
#[cfg(unix)]
pub(super) fn verify_migrated_claim(
    journal: &crate::recovery::RecoveryJournal,
    claim: &camino::Utf8Path,
    legacy: &camino::Utf8Path,
) -> Result<(), String> {
    if !claim.exists() {
        return Err(String::from("the authoritative new claim must exist"));
    }
    if !legacy.exists() {
        return Err(String::from("the new recovery must publish a fence"));
    }
    if !journal.path().is_dir() {
        return Err(String::from(
            "the new claim must replace the journal file with a migration barrier",
        ));
    }
    if journal_version(journal.path())? != 2 {
        return Err(String::from(
            "the new claim must migrate the abandoned journal schema",
        ));
    }
    if legacy_build_accepts(journal.path())? {
        return Err(String::from(
            "an older build must reject the migrated journal version",
        ));
    }
    Ok(())
}
