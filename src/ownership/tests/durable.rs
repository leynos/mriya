//! Tests for the durable/tolerant split of the ledger mutators.
//!
//! Every durable mutator reports a failed sink write to its caller, while the
//! matching `_tolerant` method keeps the old warning behaviour. The failing
//! `RecordingSink` makes both paths observable without touching the
//! filesystem.

use std::sync::Arc;

use rstest::rstest;

use super::{RecordingSink, scope};
use crate::ownership::{
    AllocationScope,
    Disposition,
    LedgerEntry,
    LedgerPersistError,
    LedgerSnapshot,
    ResourceKind,
    ResourceLedger,
    ResourceRef,
};

/// The failure the recording sink reports while its fail flag is set.
fn disk_full() -> LedgerPersistError { LedgerPersistError::new("disk full") }

/// Returns a ledger backed by a sink whose writes always fail.
fn failing_ledger(scope: AllocationScope) -> ResourceLedger {
    let sink = Arc::new(RecordingSink::default());
    let ledger = ResourceLedger::with_sink(scope, sink.clone());
    *sink.fail.lock().expect("fail flag") = true;
    ledger
}

#[rstest]
fn record_reports_a_failed_persist(scope: AllocationScope) {
    let ledger = failing_ledger(scope);

    let error = ledger
        .record(ResourceRef::server("srv-1", "zone"), Disposition::Owned)
        .expect_err("the failing sink must report the persistence failure");

    assert_eq!(error, disk_full());
    assert_eq!(
        ledger.entries().len(),
        1,
        "the record must stay in memory for cleanup"
    );
}

#[rstest]
fn replace_entries_reports_a_failed_persist(scope: AllocationScope) {
    let ledger = failing_ledger(scope);

    let error = ledger
        .replace_entries(vec![LedgerEntry::new(
            ResourceRef::server("srv-2", "zone"),
            Disposition::Borrowed,
        )])
        .expect_err("the failing sink must report the persistence failure");

    assert_eq!(error, disk_full());
    assert_eq!(
        ledger
            .find(ResourceKind::Server, "srv-2")
            .map(|entry| entry.resource.id().to_owned()),
        Some(String::from("srv-2")),
        "the replacement must stay in memory for cleanup"
    );
}

#[rstest]
fn restore_snapshot_reports_a_failed_persist(scope: AllocationScope) {
    let ledger = failing_ledger(scope);
    let snapshot = LedgerSnapshot {
        allocation: ledger.tag(),
        scope: ledger.scope(),
        entries: vec![LedgerEntry::new(
            ResourceRef::server("srv-1", "zone"),
            Disposition::Owned,
        )],
        outcome_unknown: true,
        pending_create: None,
        format_pending: true,
        format_pending_volume: None,
        reported_root_id: None,
        attachment_uncertain: None,
        root_unproven: false,
        public_addresses_unaccounted: false,
        unaccounted_public_addresses: Vec::new(),
    };

    let error = ledger
        .restore_snapshot(snapshot)
        .expect_err("the failing sink must report the persistence failure");

    assert_eq!(error, disk_full());
    assert!(
        ledger.has_unknown_outcome(),
        "the restored flag must stay in memory"
    );
    assert!(ledger.has_format_pending());
}

#[rstest]
fn mark_outcome_unknown_reports_a_failed_persist(scope: AllocationScope) {
    let ledger = failing_ledger(scope);

    let error = ledger
        .mark_outcome_unknown()
        .expect_err("the failing sink must report the persistence failure");

    assert_eq!(error, disk_full());
    assert!(
        ledger.has_unknown_outcome(),
        "the unknown outcome must stay in memory"
    );
}

#[rstest]
fn record_tolerant_collects_the_persist_failure(scope: AllocationScope) {
    let ledger = failing_ledger(scope);

    ledger.record_tolerant(ResourceRef::server("srv-1", "zone"), Disposition::Owned);

    assert_eq!(ledger.warnings(), vec![String::from("disk full")]);
    assert_eq!(ledger.entries().len(), 1);
}

#[rstest]
fn replace_entries_tolerant_collects_the_persist_failure(scope: AllocationScope) {
    let ledger = failing_ledger(scope);

    ledger.replace_entries_tolerant(vec![LedgerEntry::new(
        ResourceRef::server("srv-2", "zone"),
        Disposition::Borrowed,
    )]);

    assert_eq!(ledger.warnings(), vec![String::from("disk full")]);
    assert!(ledger.find(ResourceKind::Server, "srv-2").is_some());
}

#[rstest]
fn restore_snapshot_tolerant_collects_the_persist_failure(scope: AllocationScope) {
    let ledger = failing_ledger(scope);
    let snapshot = LedgerSnapshot {
        allocation: ledger.tag(),
        scope: ledger.scope(),
        entries: Vec::new(),
        outcome_unknown: true,
        pending_create: None,
        format_pending: false,
        format_pending_volume: None,
        reported_root_id: None,
        attachment_uncertain: None,
        root_unproven: false,
        public_addresses_unaccounted: false,
        unaccounted_public_addresses: Vec::new(),
    };

    ledger.restore_snapshot_tolerant(snapshot);

    assert_eq!(ledger.warnings(), vec![String::from("disk full")]);
    assert!(ledger.has_unknown_outcome());
}

#[rstest]
fn mark_outcome_unknown_tolerant_collects_the_persist_failure(scope: AllocationScope) {
    let ledger = failing_ledger(scope);

    ledger.mark_outcome_unknown_tolerant();

    assert_eq!(ledger.warnings(), vec![String::from("disk full")]);
    assert!(ledger.has_unknown_outcome());
}

#[rstest]
fn durable_volume_ignores_a_memory_only_entry(scope: AllocationScope) {
    let sink = Arc::new(RecordingSink::default());
    let ledger = ResourceLedger::with_sink(scope, sink.clone());
    *sink.fail.lock().expect("fail flag") = true;

    assert!(
        ledger
            .record_durable(
                ResourceRef::instance_volume("root", "fr-par-1"),
                Disposition::Owned,
            )
            .is_err(),
        "the failing sink must refuse the write"
    );

    assert!(ledger.find(ResourceKind::InstanceVolume, "root").is_some());
    assert!(
        ledger.durable_volume("root").is_none(),
        "a memory-only entry is not durable evidence"
    );
    assert!(
        ledger.durable_reported_root_id().is_none(),
        "no root identifier was durably recorded"
    );
}

#[rstest]
fn durable_volume_and_root_identifier_follow_successful_writes(scope: AllocationScope) {
    let sink = Arc::new(RecordingSink::default());
    let ledger = ResourceLedger::with_sink(scope, sink.clone());

    ledger
        .record_creation_durable(
            vec![(
                ResourceRef::instance_volume("root", "fr-par-1"),
                Disposition::Owned,
            )],
            Some("root"),
        )
        .expect("the working sink accepts the root record");

    assert_eq!(
        ledger
            .durable_volume("root")
            .map(|entry| entry.resource.id().to_owned()),
        Some(String::from("root"))
    );
    assert_eq!(ledger.durable_reported_root_id().as_deref(), Some("root"));

    *sink.fail.lock().expect("fail flag") = true;
    assert!(
        ledger
            .promote(ResourceKind::InstanceVolume, "root", Disposition::Retained)
            .is_err(),
        "the failing sink refuses the promotion"
    );
    assert!(
        ledger.durable_volume("root").is_some(),
        "a failed write leaves the previous durable entry intact"
    );
}
