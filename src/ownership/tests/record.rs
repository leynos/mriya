//! Tests for the atomic `record_all_durable` batch write.

use std::sync::Arc;

use rstest::rstest;

use super::{
    super::{AllocationScope, Disposition, LedgerError, ResourceLedger, ResourceRef},
    RecordingSink,
    scope,
};

#[rstest]
fn record_all_durable_persists_one_snapshot(scope: AllocationScope) {
    let sink = Arc::new(RecordingSink::default());
    let ledger = ResourceLedger::with_sink(scope, sink.clone());

    ledger
        .record_all_durable(vec![
            (ResourceRef::server("srv-1", "fr-par-1"), Disposition::Owned),
            (
                ResourceRef::public_ip("ip-1", "fr-par-1", true),
                Disposition::Owned,
            ),
        ])
        .expect("the in-memory journal accepts the batch");

    let snapshots = sink.snapshots.lock().expect("snapshots");
    assert_eq!(snapshots.len(), 1, "the batch must persist exactly once");
    let entries = &snapshots.first().expect("the snapshot must exist").entries;
    assert_eq!(entries.len(), 2, "one snapshot must carry the whole batch");
}

#[rstest]
fn a_failed_record_all_durable_keeps_every_entry(scope: AllocationScope) {
    let sink = Arc::new(RecordingSink::default());
    let ledger = ResourceLedger::with_sink(scope, sink.clone());
    *sink.fail.lock().expect("fail flag") = true;

    let error = ledger
        .record_all_durable(vec![
            (ResourceRef::server("srv-1", "fr-par-1"), Disposition::Owned),
            (
                ResourceRef::instance_volume("vol-1", "fr-par-1"),
                Disposition::Owned,
            ),
        ])
        .expect_err("a failing sink must report the persistence failure");

    assert_eq!(
        error,
        LedgerError::Persist {
            message: String::from("disk full"),
        }
    );
    assert_eq!(
        ledger.entries().len(),
        2,
        "every entry must stay in memory for this process to clean up"
    );
}
