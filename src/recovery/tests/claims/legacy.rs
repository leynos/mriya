//! Legacy and aged claims are refused rather than reclaimed.
//!
//! An ownerless unlocked claim cannot prove its holder exited, and an aged
//! malformed claim may belong to a paused older writer. These cases pin that
//! refusal and that a new locked claim is never displaced by the older rule.

use rstest::rstest;

#[cfg(unix)]
use super::super::age_lock;
#[cfg(unix)]
use super::super::read_text;
#[cfg(unix)]
use super::AGED;
use super::{JournalDir, journal_dir, journal_in, lock_path, write_file};

/// The subset of a new claim body the legacy owner check reads.
#[cfg(unix)]
#[derive(serde::Deserialize)]
struct LegacyClaimOwner {
    /// Recorded owner, absent on a host without `/proc`.
    #[serde(default)]
    owner: Option<crate::recovery::ProcessIdentity>,
}

/// A paused older writer that created an empty claim and resumes after the
/// new reclaimer refused it keeps the file and can still write its body.
///
/// Age alone is not proof of exit, so the new reclaimer leaves the file alone;
/// the resumed writer's token is still the one the file holds afterwards.
#[cfg(unix)]
#[rstest]
fn a_paused_legacy_writer_resumes_after_the_new_reclaimer_refuses(
    journal_dir: JournalDir,
) -> Result<(), String> {
    let journal = journal_in(&journal_dir)?;
    let lock = lock_path(&journal)?;
    write_file(&lock, "");
    age_lock(&lock, AGED)?;

    match journal_dir
        .store
        .claim(journal.path(), &crate::recovery::AmbientIdentity)
    {
        Err(crate::recovery::JournalError::MalformedClaim { path }) if path == lock => {}
        other => {
            return Err(format!(
                "the paused writer's empty claim must be refused: {other:?}"
            ));
        }
    }

    // The older writer resumes and completes the body it had started.
    write_file(&lock, r#"{"token":"legacy"}"#);
    let contents =
        read_text(&lock).map_err(|error| format!("the claim file must be readable: {error}"))?;
    if contents != r#"{"token":"legacy"}"# {
        return Err(format!(
            "the resumed legacy writer's body must remain in place: {contents:?}"
        ));
    }
    match journal_dir
        .store
        .claim(journal.path(), &crate::recovery::AmbientIdentity)
    {
        Err(crate::recovery::JournalError::UnfencedLegacyClaim { path }) if path == lock => Ok(()),
        other => Err(format!(
            "the resumed ownerless legacy claim must be refused: {other:?}"
        )),
    }
}

/// A new claim is never displaced by the older unlock-aware reclaimer logic.
///
/// The older build reclaims a parsed claim only when its recorded owner
/// provably exited; a new claim records the live current process (or no owner
/// on a host without `/proc`), so the legacy rule holds it. Reading the file
/// while the claim is held requires Unix advisory-lock semantics, so this
/// body-shape check runs only there.
#[cfg(unix)]
#[rstest]
fn a_legacy_reclaimer_cannot_displace_a_new_claim(journal_dir: JournalDir) -> Result<(), String> {
    let journal = journal_in(&journal_dir)?;
    let lock = lock_path(&journal)?;
    let held = journal_dir
        .store
        .claim(journal.path(), &crate::recovery::AmbientIdentity)
        .map_err(|error| error.to_string())?
        .ok_or_else(|| String::from("the new claim must be taken"))?;
    let body =
        read_text(&lock).map_err(|error| format!("the claim file must be readable: {error}"))?;
    drop(held);
    let parsed: LegacyClaimOwner = serde_json::from_str(&body)
        .map_err(|error| format!("a new claim must be complete JSON: {error}"))?;
    let legacy_would_reclaim = parsed
        .owner
        .is_some_and(|owner| owner.liveness() == crate::recovery::Liveness::Exited);
    if legacy_would_reclaim {
        return Err(String::from(
            "a new claim with a live owner must not be reclaimed by the legacy rule",
        ));
    }
    Ok(())
}

/// An ownerless claim from a build that did not lock the file cannot be proven
/// abandoned: no owner identifies its holder, so takeover is refused and the
/// claim file survives for the operator to inspect.
#[rstest]
fn a_fresh_ownerless_unlocked_claim_is_refused(journal_dir: JournalDir) -> Result<(), String> {
    let journal = journal_in(&journal_dir)?;
    let lock = lock_path(&journal)?;
    // No `locked` flag: a claim written before the lock existed.
    write_file(&lock, r#"{"token":"legacy"}"#);

    let result = journal_dir
        .store
        .claim(journal.path(), &crate::recovery::AmbientIdentity);

    match result {
        Err(crate::recovery::JournalError::UnfencedLegacyClaim { path }) if path == lock => {}
        other => {
            return Err(format!(
                "an ownerless unlocked claim must be refused with its path: {other:?}"
            ));
        }
    }
    if !lock.exists() {
        return Err(String::from(
            "a refused legacy claim must stay in place for the operator",
        ));
    }
    Ok(())
}

/// Age alone never proves an ownerless unlocked claim abandoned: even an old
/// one is refused rather than taken over while an old holder may resume.
#[cfg(unix)]
#[rstest]
fn an_old_ownerless_unlocked_claim_is_refused(journal_dir: JournalDir) -> Result<(), String> {
    let journal = journal_in(&journal_dir)?;
    let lock = lock_path(&journal)?;
    write_file(&lock, r#"{"token":"legacy"}"#);
    age_lock(&lock, AGED)?;

    let result = journal_dir
        .store
        .claim(journal.path(), &crate::recovery::AmbientIdentity);

    match result {
        Err(crate::recovery::JournalError::UnfencedLegacyClaim { path }) if path == lock => Ok(()),
        other => Err(format!(
            "an old ownerless unlocked claim must be refused, not reclaimed: {other:?}"
        )),
    }
}
