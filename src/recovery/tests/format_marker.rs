//! Journal-format tests for the format marker's volume identifier.
//!
//! The identifier is what lets recovery promote exactly the cache volume whose
//! formatting may have started. These tests fix both directions of the format
//! contract: a new journal records the identifier, and a journal written before
//! it existed still decodes with the marker alone.

use std::sync::Arc;

use rstest::rstest;

use super::{JournalDir, ensure_root, journal_dir, scope, write_file};
use crate::ownership::{
    AllocationScope,
    AllocationTag,
    Disposition,
    LedgerSink,
    ResourceLedger,
    ResourceRef,
};

#[rstest]
fn the_format_marker_volume_round_trips_through_the_journal(
    journal_dir: JournalDir,
    scope: AllocationScope,
) {
    let tag = AllocationTag::generate();
    let journal = journal_dir
        .store
        .handle(&tag, &crate::recovery::AmbientIdentity)
        .expect("the identity is readable");
    let ledger = ResourceLedger::with_tag(
        scope,
        tag,
        Some(Arc::new(journal.clone()) as Arc<dyn LedgerSink>),
    );
    ledger
        .record(
            ResourceRef::instance_volume("vol-cache", "fr-par-1"),
            Disposition::Owned,
        )
        .expect("the journal accepts the record");
    ledger
        .mark_format_pending("vol-cache")
        .expect("the journal accepts the marker");

    let loaded = journal_dir
        .store
        .load(journal.path())
        .expect("the journal must load");
    assert_eq!(
        loaded.format_pending_volume.as_deref(),
        Some("vol-cache"),
        "the journal must record the marked volume"
    );

    let (record, sink) = journal_dir
        .store
        .open(journal.path(), &crate::recovery::AmbientIdentity)
        .expect("the journal must open");
    let recovered = record
        .restore_ledger(sink)
        .expect("the journal accepts the restored snapshot");
    assert!(recovered.has_format_pending());
    assert_eq!(
        recovered.format_pending_volume(),
        Some(String::from("vol-cache")),
        "the recovered ledger must expose the marked volume"
    );
}

#[rstest]
fn a_legacy_journal_without_the_marked_volume_still_decodes(journal_dir: JournalDir) {
    ensure_root(&journal_dir);
    let tag = AllocationTag::generate();
    let path = journal_dir.store.journal_path(&tag);
    let legacy = serde_json::json!({
        "version": 1,
        "allocation": tag.as_str(),
        "scope": { "zone": "fr-par-1", "project_id": "project" },
        "entries": [],
        "outcome_unknown": false,
        "format_pending": true,
    });
    write_file(&path, &legacy.to_string());

    let loaded = journal_dir
        .store
        .load(&path)
        .expect("the legacy journal must load");
    assert!(
        loaded.format_pending,
        "the legacy marker must stay readable"
    );
    assert_eq!(
        loaded.format_pending_volume, None,
        "a legacy journal names no volume"
    );
}
