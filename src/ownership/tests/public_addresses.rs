//! Guard marking and operator settlement for unaccounted public addresses.
//!
//! The guard persists with the snapshot, survives a failed write in memory,
//! and clears together with the unknown-outcome flag only when an operator
//! confirms removal. Multi-address resolution lives in
//! `public_addresses_multi.rs`.

use std::sync::Arc;

use rstest::rstest;

use super::{RecordingSink, scope};
use crate::ownership::{
    AllocationScope,
    CreateGuards,
    Disposition,
    LedgerSnapshot,
    ResourceKind,
    ResourceLedger,
    ResourceRef,
    UnaccountedPublicAddress,
};

/// Writes an owned server and the legacy guard-only marker into `ledger`.
fn mark_legacy_guard(ledger: &ResourceLedger) {
    ledger
        .record_creation_with_guards_durable(
            vec![(ResourceRef::server("srv-1", "fr-par-1"), Disposition::Owned)],
            None,
            CreateGuards::default(),
        )
        .expect("the in-memory ledger records the server");
    ledger
        .mark_public_addresses_unaccounted()
        .expect("the in-memory ledger records the guard");
    ledger
        .mark_outcome_unknown()
        .expect("the in-memory ledger records the unknown outcome");
}

/// Returns the snapshot most recently accepted by `sink`.
fn latest(sink: &RecordingSink) -> crate::ownership::LedgerSnapshot {
    sink.snapshots
        .lock()
        .expect("snapshots")
        .last()
        .cloned()
        .expect("at least one snapshot was persisted")
}

#[rstest]
fn marking_unaccounted_addresses_persists_the_guard(scope: AllocationScope) {
    let sink = Arc::new(RecordingSink::default());
    let ledger = ResourceLedger::with_sink(scope, sink.clone());

    ledger
        .mark_public_addresses_unaccounted()
        .expect("the recording sink accepts the guard");

    assert!(ledger.has_unaccounted_public_addresses());
    assert!(latest(&sink).public_addresses_unaccounted);
}

#[rstest]
fn settling_without_the_guard_is_already_settled(scope: AllocationScope) {
    let ledger = ResourceLedger::in_memory(scope);

    ledger
        .settle_unaccounted_public_addresses_removed()
        .expect("an unguarded journal is already settled");

    assert!(!ledger.has_unaccounted_public_addresses());
}

#[rstest]
fn a_failed_guard_write_keeps_the_in_memory_guard(scope: AllocationScope) {
    let sink = Arc::new(RecordingSink::default());
    let ledger = ResourceLedger::with_sink(scope, sink.clone());
    *sink.fail.lock().expect("fail flag") = true;

    let error = ledger
        .mark_public_addresses_unaccounted()
        .expect_err("the failing sink must report the write failure");

    assert_eq!(error.message, "disk full");
    assert!(
        ledger.has_unaccounted_public_addresses(),
        "the in-memory guard still protects the allocation"
    );
}

#[rstest]
fn a_legacy_guard_without_entries_is_an_unknown_count(scope: AllocationScope) {
    let sink = Arc::new(RecordingSink::default());
    let ledger = ResourceLedger::with_sink(scope.clone(), sink.clone());
    mark_legacy_guard(&ledger);
    let snapshot = LedgerSnapshot {
        allocation: ledger.tag(),
        scope: ledger.scope(),
        entries: ledger.entries(),
        outcome_unknown: true,
        pending_create: None,
        format_pending: false,
        format_pending_volume: None,
        reported_root_id: None,
        attachment_uncertain: None,
        root_unproven: false,
        public_addresses_unaccounted: true,
        unaccounted_public_addresses: Vec::new(),
    };

    let restored = ResourceLedger::in_memory(scope);
    restored
        .restore_snapshot(snapshot)
        .expect("the in-memory ledger persists");

    assert_eq!(
        restored.unaccounted_public_addresses(),
        vec![UnaccountedPublicAddress::unknown_count()],
        "a guard without entries must not assume exactly one address"
    );
    let error = restored
        .resolve_unaccounted_public_address("ip-orphan")
        .expect_err("one identifier cannot account for an unknown number of addresses");
    assert!(error.message.contains("unknown number"), "{error}");
    assert!(restored.has_unaccounted_public_addresses());
    assert!(restored.has_unknown_outcome());
    assert_eq!(
        ledger.unaccounted_public_addresses(),
        vec![UnaccountedPublicAddress::unknown_count()]
    );
    assert!(latest(&sink).public_addresses_unaccounted);
}

#[rstest]
fn a_legacy_guard_settles_after_confirmed_removal(scope: AllocationScope) {
    let sink = Arc::new(RecordingSink::default());
    let ledger = ResourceLedger::with_sink(scope, sink.clone());
    mark_legacy_guard(&ledger);

    ledger
        .settle_unaccounted_public_addresses_removed()
        .expect("the operator confirmed removal");

    assert_eq!(ledger.unaccounted_public_addresses(), Vec::new());
    assert!(!ledger.has_unaccounted_public_addresses());
    assert!(!ledger.has_unknown_outcome());
    let snapshot = latest(&sink);
    assert!(!snapshot.public_addresses_unaccounted);
    assert_eq!(snapshot.unaccounted_public_addresses, Vec::new());
}

#[rstest]
fn resolving_an_address_without_the_guard_is_refused(scope: AllocationScope) {
    let ledger = ResourceLedger::in_memory(scope);

    let error = ledger
        .resolve_unaccounted_public_address("ip-orphan")
        .expect_err("a settled journal needs no address resolution");

    assert!(error.message.contains("does not carry"), "{error}");
    assert!(
        ledger.find(ResourceKind::PublicIp, "ip-orphan").is_none(),
        "a refused resolution must not record the address"
    );
}
