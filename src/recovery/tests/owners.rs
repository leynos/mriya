//! Journal-owner identity tests.

use std::sync::Arc;

use rstest::rstest;

use super::{JournalDir, journal_dir, journal_in, scope, write_file};
use crate::ownership::{AllocationScope, AllocationTag, LedgerSink};

#[rstest]
fn a_persisted_journal_records_its_owner(journal_dir: JournalDir, scope: AllocationScope) {
    let tag = AllocationTag::generate();
    let journal = journal_dir
        .store
        .handle(&tag, &crate::recovery::AmbientIdentity)
        .expect("the identity is readable");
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
    let current = match crate::recovery::ProcessIdentity::current() {
        Ok(current) => current,
        Err(crate::recovery::IdentityReadError::ProcUnavailable { .. }) => {
            assert!(
                record.owner.is_none(),
                "a host without /proc must record no owner"
            );
            return;
        }
        Err(error) => panic!("the identity read must succeed or report no /proc: {error}"),
    };
    match record.owner {
        Some(owner) => {
            assert_eq!(owner, current);
            assert!(
                owner
                    .is_alive()
                    .expect("the identity read must succeed for a process just identified"),
                "the current process is alive"
            );
        }
        None => panic!("the journal must record the current owner"),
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
    let journal = journal_dir
        .store
        .handle(&tag, &crate::recovery::AmbientIdentity)
        .expect("the identity is readable");
    let record = crate::recovery::JournalRecord {
        version: crate::recovery::JOURNAL_VERSION,
        allocation: tag.into(),
        scope: scope.into(),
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
    match owner.is_alive() {
        Ok(false) => {}
        Ok(true) => panic!("a stale owner must not count as alive"),
        Err(error) => assert!(
            matches!(
                error,
                crate::recovery::IdentityReadError::ProcUnavailable { .. }
            ),
            "an unreadable host must not turn into a false liveness answer: {error}"
        ),
    }
}

#[rstest]
fn an_abandoned_claim_is_reclaimed(
    journal_dir: JournalDir,
    scope: AllocationScope,
) -> Result<(), String> {
    let tag = AllocationTag::generate();
    let journal = journal_dir
        .store
        .handle(&tag, &crate::recovery::AmbientIdentity)
        .expect("the identity is readable");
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
            ".{name}.claim",
            name = journal
                .path()
                .file_name()
                .ok_or_else(|| String::from("the journal has a name"))?
        ));
    write_file(&lock, r#"{"owner":{"pid":4294967295,"start_time":0}}"#);

    let claim = journal_dir
        .store
        .claim(journal.path(), &crate::recovery::AmbientIdentity)
        .map_err(|error| error.to_string())?;

    if claim.is_none() {
        return Err(String::from("a dead owner's claim must be reclaimable"));
    }
    Ok(())
}

/// Identity source whose read fails with a chosen error class.
struct FailedIdentity(crate::recovery::IdentityReadError);

impl crate::recovery::IdentitySource for FailedIdentity {
    fn current(
        &self,
    ) -> Result<crate::recovery::ProcessIdentity, crate::recovery::IdentityReadError> {
        match &self.0 {
            crate::recovery::IdentityReadError::ProcUnavailable { source } => {
                Err(crate::recovery::IdentityReadError::ProcUnavailable {
                    source: std::io::Error::new(source.kind(), source.to_string()),
                })
            }
            crate::recovery::IdentityReadError::EntryMissing { pid } => {
                Err(crate::recovery::IdentityReadError::EntryMissing { pid: *pid })
            }
            crate::recovery::IdentityReadError::EntryUnreadable { pid, source } => {
                Err(crate::recovery::IdentityReadError::EntryUnreadable {
                    pid: *pid,
                    source: std::io::Error::new(source.kind(), source.to_string()),
                })
            }
            crate::recovery::IdentityReadError::StartTimeUnreadable { pid } => {
                Err(crate::recovery::IdentityReadError::StartTimeUnreadable { pid: *pid })
            }
        }
    }
}

#[rstest]
fn a_failed_identity_read_is_reported_by_handle(journal_dir: JournalDir) {
    let identity = FailedIdentity(crate::recovery::IdentityReadError::EntryUnreadable {
        pid: std::process::id(),
        source: std::io::Error::other("denied"),
    });
    let error = journal_dir
        .store
        .handle(&AllocationTag::generate(), &identity)
        .expect_err("an unreadable owner must fail the handle");
    assert!(
        matches!(error, crate::recovery::JournalError::Identity(_)),
        "{error:?}"
    );
}

#[rstest]
fn an_unavailable_proc_records_an_ownerless_journal(
    journal_dir: JournalDir,
    scope: AllocationScope,
) {
    let identity = FailedIdentity(crate::recovery::IdentityReadError::ProcUnavailable {
        source: std::io::Error::from(std::io::ErrorKind::NotFound),
    });
    let tag = AllocationTag::generate();
    let journal = journal_dir
        .store
        .handle(&tag, &identity)
        .expect("an unavailable proc filesystem records no owner");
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
    assert!(record.owner.is_none(), "the journal must be ownerless");
}

#[rstest]
fn a_failed_identity_read_is_reported_by_claim(journal_dir: JournalDir) -> Result<(), String> {
    let journal = journal_in(&journal_dir)?;
    let identity = FailedIdentity(crate::recovery::IdentityReadError::StartTimeUnreadable {
        pid: std::process::id(),
    });
    let result = journal_dir.store.claim(journal.path(), &identity);
    match result {
        Err(crate::recovery::JournalError::Identity(_)) => Ok(()),
        other => Err(format!(
            "claim must surface the identity failure: {other:?}"
        )),
    }
}
