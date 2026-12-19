//! Claim lifecycles: malformed bodies, locked and unlocked holders, reclaimers.

use std::{
    sync::{Arc, Barrier},
    thread,
};

use rstest::rstest;

#[cfg(unix)]
use super::age_lock;
use super::{JournalDir, journal_dir, journal_in, lock_path, write_file};

/// An empty body is a claimant that has not written its owner yet, not proof
/// that the holder exited.
///
/// The empty body is fresh, so it is inside the grace period and must be left
/// alone; renaming it would displace a live claim once the writer confirms its
/// token.
#[rstest]
fn a_fresh_empty_claim_body_is_not_reclaimed(journal_dir: JournalDir) -> Result<(), String> {
    let journal = journal_in(&journal_dir)?;
    write_file(&lock_path(&journal)?, "");
    let claim = journal_dir
        .store
        .claim(journal.path(), &crate::recovery::AmbientIdentity)
        .map_err(|error| error.to_string())?;
    if claim.is_some() {
        return Err(String::from(
            "an empty lock body must not count as proof that its owner exited",
        ));
    }
    Ok(())
}

/// A malformed body older than the grace period is reclaimed, so a claim left
/// by a crash during the write does not block recovery for ever.
#[cfg(unix)]
#[rstest]
fn an_old_malformed_claim_is_reclaimed(journal_dir: JournalDir) -> Result<(), String> {
    let journal = journal_in(&journal_dir)?;
    let lock = lock_path(&journal)?;
    write_file(&lock, "{not json");
    age_lock(
        &lock,
        crate::recovery::MALFORMED_CLAIM_GRACE + std::time::Duration::from_secs(1),
    )?;

    let claim = journal_dir
        .store
        .claim(journal.path(), &crate::recovery::AmbientIdentity)
        .map_err(|error| error.to_string())?;
    if claim.is_none() {
        return Err(String::from(
            "a malformed body older than the grace period must be reclaimed",
        ));
    }
    Ok(())
}

/// A fresh malformed body is left alone: it can only be a write in progress.
#[rstest]
fn a_fresh_malformed_claim_is_not_reclaimed(journal_dir: JournalDir) -> Result<(), String> {
    let journal = journal_in(&journal_dir)?;
    write_file(&lock_path(&journal)?, "{not json");

    let claim = journal_dir
        .store
        .claim(journal.path(), &crate::recovery::AmbientIdentity)
        .map_err(|error| error.to_string())?;
    if claim.is_some() {
        return Err(String::from(
            "a malformed body inside the grace period must not be reclaimed",
        ));
    }
    Ok(())
}

/// A live claimant never loses its claim, even when a second claimant arrives
/// while it holds the journal.
///
/// The first claim is taken and held; a second claim on the same journal must
/// be refused, and the first claim's file must still exist afterwards.
#[rstest]
fn a_live_claim_is_never_displaced(journal_dir: JournalDir) -> Result<(), String> {
    let journal = journal_in(&journal_dir)?;
    let held = journal_dir
        .store
        .claim(journal.path(), &crate::recovery::AmbientIdentity)
        .map_err(|error| error.to_string())?
        .ok_or_else(|| String::from("the first claim must be taken"))?;

    let second = journal_dir
        .store
        .claim(journal.path(), &crate::recovery::AmbientIdentity)
        .map_err(|error| error.to_string())?;

    if second.is_some() {
        return Err(String::from(
            "a live claim must never be displaced by a second claimant",
        ));
    }
    if !lock_path(&journal)?.exists() {
        return Err(String::from(
            "the live claim's lock file must survive the refused takeover",
        ));
    }
    drop(held);
    Ok(())
}

/// A live claim holds the exclusive claim lock for the whole replay, so a
/// second claimant proves it live by failing to take that lock — no owner is
/// needed, which is what makes a host without `/proc` safe.
#[rstest]
fn a_locked_claim_excludes_a_second_claimant(journal_dir: JournalDir) -> Result<(), String> {
    let journal = journal_in(&journal_dir)?;
    let held = journal_dir
        .store
        .claim(journal.path(), &crate::recovery::AmbientIdentity)
        .map_err(|error| error.to_string())?
        .ok_or_else(|| String::from("the first claim must be taken"))?;
    // Overwrite the body with an ownerless, locked one, as a host without
    // `/proc` would write it. The lock the first claim holds is what must
    // exclude the second, not the body.
    write_file(
        &lock_path(&journal)?,
        r#"{"token":"first-claimant","locked":true}"#,
    );

    let second = journal_dir
        .store
        .claim(journal.path(), &crate::recovery::AmbientIdentity)
        .map_err(|error| error.to_string())?;

    if second.is_some() {
        return Err(String::from(
            "a live locked claim must exclude a second claimant",
        ));
    }
    drop(held);
    Ok(())
}

/// A dead locked holder is reclaimed at once, however fresh the claim is: the
/// kernel released its lock when it died. This is the ownerless host's answer
/// to "a killed recovery must not block its journal for ever".
#[rstest]
fn a_dead_locked_claim_is_reclaimed_without_waiting(journal_dir: JournalDir) -> Result<(), String> {
    let journal = journal_in(&journal_dir)?;
    // A locked, ownerless body with no live holder is exactly what a killed
    // recovery on a host without `/proc` leaves behind.
    write_file(&lock_path(&journal)?, r#"{"token":"dead","locked":true}"#);

    let claim = journal_dir
        .store
        .claim(journal.path(), &crate::recovery::AmbientIdentity)
        .map_err(|error| error.to_string())?;

    if claim.is_none() {
        return Err(String::from(
            "a dead locked claim must be reclaimed without a staleness wait",
        ));
    }
    Ok(())
}

/// A fresh ownerless claim from a build that did not lock the file is left
/// alone until the staleness window passes, so a live unlocked holder keeps
/// its journal.
#[rstest]
fn a_fresh_ownerless_unlocked_claim_is_not_reclaimed(
    journal_dir: JournalDir,
) -> Result<(), String> {
    let journal = journal_in(&journal_dir)?;
    // No `locked` flag: a claim written before the lock existed.
    write_file(&lock_path(&journal)?, r#"{"token":"legacy"}"#);

    let claim = journal_dir
        .store
        .claim(journal.path(), &crate::recovery::AmbientIdentity)
        .map_err(|error| error.to_string())?;

    if claim.is_some() {
        return Err(String::from(
            "a fresh ownerless unlocked claim must not be reclaimed",
        ));
    }
    Ok(())
}

/// Once the staleness window passes, that same unlocked claim is reclaimed, so
/// a killed recovery on a host without `/proc` does not block its journal for
/// ever.
#[cfg(unix)]
#[rstest]
fn an_old_ownerless_unlocked_claim_is_reclaimed(journal_dir: JournalDir) -> Result<(), String> {
    let journal = journal_in(&journal_dir)?;
    let lock = lock_path(&journal)?;
    write_file(&lock, r#"{"token":"legacy"}"#);
    age_lock(
        &lock,
        crate::recovery::CLAIM_STALENESS_WINDOW + std::time::Duration::from_secs(1),
    )?;

    let claim = journal_dir
        .store
        .claim(journal.path(), &crate::recovery::AmbientIdentity)
        .map_err(|error| error.to_string())?;

    if claim.is_none() {
        return Err(String::from(
            "an ownerless claim older than the staleness window must be reclaimed",
        ));
    }
    Ok(())
}

/// Two live recoveries never replay one journal: the claim is exclusive, so a
/// second attempt on a held journal is refused while the first holds it, and
/// only succeeds once the first releases it.
#[rstest]
fn two_live_recoveries_never_both_hold_one_journal(journal_dir: JournalDir) -> Result<(), String> {
    let journal = journal_in(&journal_dir)?;
    let first = journal_dir
        .store
        .claim(journal.path(), &crate::recovery::AmbientIdentity)
        .map_err(|error| error.to_string())?
        .ok_or_else(|| String::from("the first claim must be taken"))?;
    let second = journal_dir
        .store
        .claim(journal.path(), &crate::recovery::AmbientIdentity)
        .map_err(|error| error.to_string())?;
    if second.is_some() {
        return Err(String::from(
            "the second live claimant must not take a held journal",
        ));
    }
    drop(first);
    let third = journal_dir
        .store
        .claim(journal.path(), &crate::recovery::AmbientIdentity)
        .map_err(|error| error.to_string())?;
    if third.is_none() {
        return Err(String::from(
            "the journal must be claimable again once its holder released it",
        ));
    }
    Ok(())
}

#[rstest]
fn a_live_owners_claim_is_not_taken_over(journal_dir: JournalDir) -> Result<(), String> {
    let Ok(owner) = crate::recovery::ProcessIdentity::current() else {
        // A host without /proc records no owner; the ownerless case above is
        // the policy that applies there.
        return Ok(());
    };
    let journal = journal_in(&journal_dir)?;
    let body = format!(
        r#"{{"owner":{{"pid":{pid},"start_time":{start}}},"token":"live"}}"#,
        pid = owner.pid,
        start = owner.start_time
    );
    write_file(&lock_path(&journal)?, &body);

    let claim = journal_dir
        .store
        .claim(journal.path(), &crate::recovery::AmbientIdentity)
        .map_err(|error| error.to_string())?;

    if claim.is_some() {
        return Err(String::from("a live owner's claim must not be taken over"));
    }
    Ok(())
}

#[rstest]
fn two_concurrent_reclaimers_never_both_hold_the_claim(
    journal_dir: JournalDir,
) -> Result<(), String> {
    let mut winners = 0;
    for _ in 0..16 {
        let journal = journal_in(&journal_dir)?;
        let lock = lock_path(&journal)?;
        write_file(&lock, r#"{"owner":{"pid":4294967295,"start_time":0}}"#);
        let barrier = Arc::new(Barrier::new(2));
        let mut workers = Vec::with_capacity(2);
        for _ in 0..2 {
            let store = journal_dir.store.clone();
            let path = journal.path().to_path_buf();
            let shared = Arc::clone(&barrier);
            workers.push(thread::spawn(move || {
                shared.wait();
                store.claim(&path, &crate::recovery::AmbientIdentity)
            }));
        }
        let mut claims = Vec::with_capacity(2);
        for worker in workers {
            let claim = worker
                .join()
                .map_err(|_| String::from("a reclaimer panicked"))?
                .map_err(|error| error.to_string())?;
            claims.push(claim);
        }
        let held = claims.iter().flatten().count();
        if held > 1 {
            return Err(format!("{held} reclaimers held the same claim"));
        }
        winners += held;
    }
    if winners == 0 {
        return Err(String::from(
            "a stale claim must be reclaimed by at least one contender",
        ));
    }
    Ok(())
}

/// A held Windows claim lock rejects another handle and is released on drop.
///
/// This directly probes `lock_claim_file`: if it dropped its converted handle,
/// the second probe would acquire the lock while the claim is still held.
#[cfg(windows)]
#[rstest]
fn a_held_windows_claim_rejects_another_handle(journal_dir: JournalDir) -> Result<(), String> {
    let journal = journal_in(&journal_dir)?;
    let claim = journal_dir
        .store
        .claim(journal.path(), &crate::recovery::AmbientIdentity)
        .map_err(|error| error.to_string())?
        .ok_or_else(|| String::from("the first claim must be taken"))?;
    let lock = lock_path(&journal)?;
    let probe = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(lock.as_std_path())
        .map_err(|error| format!("the claim file must open: {error}"))?;
    match probe.try_lock() {
        Err(std::fs::TryLockError::WouldBlock) => {}
        Ok(()) => return Err(String::from("a held claim must reject another handle")),
        Err(std::fs::TryLockError::Error(error)) => {
            return Err(format!("the claim lock probe failed: {error}"));
        }
    }
    drop(claim);
    let after = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(lock.as_std_path())
        .map_err(|error| format!("the claim file must reopen: {error}"))?;
    match after.try_lock() {
        Ok(()) => Ok(()),
        Err(std::fs::TryLockError::WouldBlock) => {
            Err(String::from("the dropped claim must release its lock"))
        }
        Err(std::fs::TryLockError::Error(error)) => {
            Err(format!("the release probe failed: {error}"))
        }
    }
}
