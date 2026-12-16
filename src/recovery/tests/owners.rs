//! Journal-owner identity and replay-claim tests.

use std::{
    sync::{Arc, Barrier},
    thread,
};

use rstest::rstest;

use super::{JournalDir, journal_dir, scope, write_file};
use crate::ownership::{AllocationScope, AllocationTag, LedgerSink};

#[rstest]
fn a_persisted_journal_records_its_owner(journal_dir: JournalDir, scope: AllocationScope) {
    let tag = AllocationTag::generate();
    let journal = journal_dir.store.handle(&tag);
    let ledger = crate::ownership::ResourceLedger::with_tag(
        scope,
        tag,
        Some(Arc::new(journal.clone()) as Arc<dyn LedgerSink>),
    );
    ledger
        .persist_initial()
        .expect("the initial journal must persist");

    let record = journal_dir
        .store
        .load(journal.path())
        .expect("the journal must load");
    match (crate::recovery::ProcessIdentity::current(), record.owner) {
        // Hosts without `/proc` cannot identify an owner; the journal is then
        // ownerless, which recovery refuses to replay without `--force`.
        (None, None) => {}
        (Some(current), Some(owner)) => {
            assert_eq!(owner, current);
            assert!(owner.is_alive(), "the current process is alive");
        }
        (expected, actual) => {
            panic!("owner availability must match: expected {expected:?}, got {actual:?}");
        }
    }
}

#[rstest]
fn an_ownerless_journal_keeps_no_owner(
    journal_dir: JournalDir,
    scope: AllocationScope,
) -> Result<(), String> {
    cap_std::fs_utf8::Dir::create_ambient_dir_all(
        journal_dir.store.root(),
        cap_std::ambient_authority(),
    )
    .expect("the journal directory must be created");
    let path = journal_dir.store.root().join("mriya-alloc-ownerless.json");
    write_file(
        &path,
        &format!(
            r#"{{"version":1,"allocation":"mriya-alloc-ownerless","scope":{{"zone":"{zone}","project_id":"{project}"}},"entries":[],"outcome_unknown":false}}"#,
            zone = scope.zone,
            project = scope.project_id
        ),
    );
    let record = journal_dir
        .store
        .load(&path)
        .map_err(|error| error.to_string())?;
    if record.owner.is_some() {
        return Err(String::from("an ownerless journal must keep no owner"));
    }
    Ok(())
}

#[rstest]
fn a_dead_owner_is_not_reported_alive(journal_dir: JournalDir, scope: AllocationScope) {
    cap_std::fs_utf8::Dir::create_ambient_dir_all(
        journal_dir.store.root(),
        cap_std::ambient_authority(),
    )
    .expect("the journal directory must be created");
    let tag = AllocationTag::generate();
    let journal = journal_dir.store.handle(&tag);
    let record = crate::recovery::JournalRecord {
        version: crate::recovery::JOURNAL_VERSION,
        allocation: tag,
        scope,
        entries: Vec::new(),
        outcome_unknown: false,
        pending_create: None,
        format_pending: false,
        format_pending_volume: None,
        // A process id the kernel has no start time for cannot be alive.
        owner: Some(crate::recovery::ProcessIdentity {
            pid: u32::MAX,
            start_time: 0,
        }),
    };
    let path = journal.path().to_path_buf();
    write_file(
        &path,
        &serde_json::to_string(&record).expect("the record must serialize"),
    );
    let loaded = journal_dir
        .store
        .load(&path)
        .expect("the journal must load");
    let owner = loaded.owner.expect("the owner must round-trip");
    assert!(!owner.is_alive(), "a stale owner must not count as alive");
}

#[rstest]
fn an_abandoned_claim_is_reclaimed(
    journal_dir: JournalDir,
    scope: AllocationScope,
) -> Result<(), String> {
    let tag = AllocationTag::generate();
    let journal = journal_dir.store.handle(&tag);
    let ledger = crate::ownership::ResourceLedger::with_tag(
        scope,
        tag,
        Some(Arc::new(journal.clone()) as Arc<dyn LedgerSink>),
    );
    ledger
        .persist_initial()
        .map_err(|error| error.message.clone())?;
    let lock = journal
        .path()
        .parent()
        .ok_or_else(|| String::from("the journal has a parent"))?
        .join(format!(
            ".{name}.lock",
            name = journal
                .path()
                .file_name()
                .ok_or_else(|| String::from("the journal has a name"))?
        ));
    write_file(&lock, r#"{"owner":{"pid":4294967295,"start_time":0}}"#);

    let claim = journal_dir
        .store
        .claim(journal.path())
        .map_err(|error| error.to_string())?;

    if claim.is_none() {
        return Err(String::from("a dead owner's claim must be reclaimable"));
    }
    Ok(())
}

/// Returns the lock-file path a claim on `journal` uses.
fn lock_path(journal: &crate::recovery::RecoveryJournal) -> Result<camino::Utf8PathBuf, String> {
    let parent = journal
        .path()
        .parent()
        .ok_or_else(|| String::from("the journal has a parent"))?;
    let name = journal
        .path()
        .file_name()
        .ok_or_else(|| String::from("the journal has a name"))?;
    Ok(parent.join(format!(".{name}.lock")))
}

/// Creates the journal directory and a journal handle for a new tag.
fn journal_in(dir: &JournalDir) -> Result<crate::recovery::RecoveryJournal, String> {
    use cap_std::{ambient_authority, fs_utf8::Dir};
    Dir::create_ambient_dir_all(dir.store.root(), ambient_authority())
        .map_err(|error| format!("the journal directory must be created: {error}"))?;
    let tag = AllocationTag::generate();
    Ok(dir.store.handle(&tag))
}

/// Sets the lock file's modification time to `age` before now.
///
/// The reclaimer judges a malformed body by its mtime, so a test must be able
/// to age the file without waiting for the grace period to pass. Setting times
/// needs a platform call the processing crate does not otherwise expose, and
/// this suite only runs on Unix hosts.
#[cfg(unix)]
fn age_lock(lock: &camino::Utf8Path, age: std::time::Duration) -> Result<(), String> {
    use std::time::{SystemTime, UNIX_EPOCH};

    use cap_std::{ambient_authority, fs_utf8::Dir};

    let parent = lock
        .parent()
        .ok_or_else(|| String::from("the lock has a parent"))?;
    let seconds = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|now| now.checked_sub(age))
        .ok_or_else(|| String::from("the aged time must be representable"))?
        .as_secs();
    let stamp =
        i64::try_from(seconds).map_err(|_| String::from("the aged time must fit a timestamp"))?;
    let times = rustix::fs::Timestamps {
        last_access: rustix::fs::Timespec {
            tv_sec: stamp,
            tv_nsec: 0,
        },
        last_modification: rustix::fs::Timespec {
            tv_sec: stamp,
            tv_nsec: 0,
        },
    };
    let dir = Dir::open_ambient_dir(parent, ambient_authority())
        .map_err(|error| format!("the lock directory must open: {error}"))?;
    let name = lock
        .file_name()
        .ok_or_else(|| String::from("the lock has a name"))?;
    rustix::fs::utimensat(&dir, name, &times, rustix::fs::AtFlags::empty())
        .map_err(|error| format!("the lock mtime must be set: {error}"))
}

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
        .claim(journal.path())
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
        .claim(journal.path())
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
        .claim(journal.path())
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
        .claim(journal.path())
        .map_err(|error| error.to_string())?
        .ok_or_else(|| String::from("the first claim must be taken"))?;

    let second = journal_dir
        .store
        .claim(journal.path())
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

#[rstest]
fn an_ownerless_claim_excludes_a_second_claimant(journal_dir: JournalDir) -> Result<(), String> {
    let journal = journal_in(&journal_dir)?;
    // A parseable body without an owner is a claimant on a host where the
    // process could not be identified. It may still be running, so a second
    // claimant must not take the journal it is replaying.
    write_file(&lock_path(&journal)?, r#"{"token":"first-claimant"}"#);

    let claim = journal_dir
        .store
        .claim(journal.path())
        .map_err(|error| error.to_string())?;

    if claim.is_some() {
        return Err(String::from(
            "an ownerless claim must exclude a second claimant",
        ));
    }
    Ok(())
}

#[rstest]
fn a_live_owners_claim_is_not_taken_over(journal_dir: JournalDir) -> Result<(), String> {
    let Some(owner) = crate::recovery::ProcessIdentity::current() else {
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
        .claim(journal.path())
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
                store.claim(&path)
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
