//! Recovery tests for journal claims and ledger restoration.

use std::sync::Arc;

use rstest::rstest;

use super::{JournalDir, journal_dir, scope};
use crate::ownership::{
    AllocationScope,
    AllocationTag,
    Disposition,
    LedgerSink,
    ResourceKind,
    ResourceRef,
};

#[rstest]
fn a_claim_excludes_a_second_recovery(journal_dir: JournalDir, scope: AllocationScope) {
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

    let first = journal_dir
        .store
        .claim(journal.path(), &crate::recovery::AmbientIdentity)
        .expect("claiming a free journal must succeed");
    assert!(first.is_some(), "the first claim must be granted");
    assert!(
        journal_dir
            .store
            .claim(journal.path(), &crate::recovery::AmbientIdentity)
            .expect("the contention check must run")
            .is_none(),
        "a held claim must exclude a second recovery"
    );
    drop(first);
    assert!(
        journal_dir
            .store
            .claim(journal.path(), &crate::recovery::AmbientIdentity)
            .expect("the released claim must be available")
            .is_some(),
        "dropping the claim must release it"
    );
}

#[rstest]
fn a_recovered_ledger_preloads_and_re_persists_the_record(
    journal_dir: JournalDir,
    scope: AllocationScope,
) {
    let tag = AllocationTag::generate();
    let journal = journal_dir
        .store
        .handle(&tag, &crate::recovery::AmbientIdentity)
        .expect("the identity is readable");
    let written = crate::ownership::ResourceLedger::with_tag(
        scope,
        tag,
        Some(Arc::new(journal.clone()) as Arc<dyn LedgerSink>),
    );
    written
        .record(
            ResourceRef::block_volume("vol-block", "fr-par-1"),
            Disposition::Owned,
        )
        .expect("the journal accepts the record");

    let (record, sink) = journal_dir
        .store
        .open(journal.path(), &crate::recovery::AmbientIdentity)
        .expect("the journal must open");
    let recovered = record
        .restore_ledger(sink)
        .expect("the journal accepts the restored snapshot");
    assert_eq!(
        recovered
            .find(ResourceKind::BlockVolume, "vol-block")
            .expect("the entry must be preloaded")
            .disposition,
        Disposition::Owned
    );

    recovered
        .promote(
            ResourceKind::BlockVolume,
            "vol-block",
            Disposition::Retained,
        )
        .expect("the recovered entry can be promoted");
    let reloaded = journal_dir
        .store
        .load(journal.path())
        .expect("the rewritten journal must load");
    assert_eq!(
        reloaded.entries.first().map(|entry| entry.disposition),
        Some(crate::recovery::JournalDisposition::Retained)
    );
}
