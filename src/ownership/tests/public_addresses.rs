//! Guard marking and operator settlement for unaccounted public addresses.
//!
//! The guard is the only record that a create response reported a public
//! address which could not be accounted for. These cases pin that it persists
//! with the snapshot, survives a failed write in memory, and clears together
//! with the unknown-outcome flag only when an operator confirms removal.

use std::sync::Arc;

use rstest::rstest;

use super::{RecordingSink, scope};
use crate::ownership::{
    AllocationScope,
    CreateGuards,
    Disposition,
    ResourceKind,
    ResourceLedger,
    ResourceRef,
};

/// Writes an owned server and the public-address guard into `ledger`.
fn mark_unaccounted(ledger: &ResourceLedger) {
    ledger
        .record_creation_with_guards_durable(
            vec![(ResourceRef::server("srv-1", "fr-par-1"), Disposition::Owned)],
            None,
            CreateGuards {
                public_addresses_unaccounted: true,
                ..CreateGuards::default()
            },
        )
        .expect("the in-memory ledger records the guarded creation");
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
fn settling_removed_addresses_clears_the_guard_and_unknown_outcome(scope: AllocationScope) {
    let sink = Arc::new(RecordingSink::default());
    let ledger = ResourceLedger::with_sink(scope, sink.clone());
    mark_unaccounted(&ledger);

    ledger
        .settle_unaccounted_public_addresses_removed()
        .expect("the operator confirmed removal");

    assert!(!ledger.has_unaccounted_public_addresses());
    assert!(!ledger.has_unknown_outcome());
    let snapshot = latest(&sink);
    assert!(!snapshot.public_addresses_unaccounted);
    assert!(!snapshot.outcome_unknown);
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
fn resolving_a_verified_address_records_it_owned_and_clears_both_markers(scope: AllocationScope) {
    let sink = Arc::new(RecordingSink::default());
    let ledger = ResourceLedger::with_sink(scope, sink.clone());
    mark_unaccounted(&ledger);

    ledger
        .resolve_unaccounted_public_address("ip-orphan")
        .expect("the verified address is recorded");

    let entry = ledger
        .find(ResourceKind::PublicIp, "ip-orphan")
        .expect("the verified address is recorded");
    assert_eq!(entry.disposition, Disposition::Owned);
    assert_eq!(
        entry.resource.ip_dynamic(),
        Some(true),
        "the operator verified a dynamic address"
    );
    assert!(!ledger.has_unaccounted_public_addresses());
    assert!(!ledger.has_unknown_outcome());
    let snapshot = latest(&sink);
    assert!(!snapshot.public_addresses_unaccounted);
    assert!(!snapshot.outcome_unknown);
    assert!(
        snapshot
            .entries
            .iter()
            .any(|item| item.resource.matches(ResourceKind::PublicIp, "ip-orphan")),
        "the verified address must persist with the settled snapshot"
    );
}

#[rstest]
fn resolving_a_blank_address_is_refused(scope: AllocationScope) {
    let ledger = ResourceLedger::in_memory(scope);
    mark_unaccounted(&ledger);

    let error = ledger
        .resolve_unaccounted_public_address("   ")
        .expect_err("a blank identifier cannot be verified address evidence");

    assert!(error.message.contains("must not be blank"), "{error}");
    assert!(ledger.has_unaccounted_public_addresses());
    assert!(ledger.has_unknown_outcome());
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

#[rstest]
fn a_failed_address_resolution_write_still_clears_the_in_memory_guard(scope: AllocationScope) {
    let sink = Arc::new(RecordingSink::default());
    let ledger = ResourceLedger::with_sink(scope, sink.clone());
    mark_unaccounted(&ledger);
    *sink.fail.lock().expect("fail flag") = true;

    let error = ledger
        .resolve_unaccounted_public_address("ip-orphan")
        .expect_err("the failing sink must report the write failure");

    assert_eq!(error.message, "disk full");
    assert!(!ledger.has_unaccounted_public_addresses());
    assert!(!ledger.has_unknown_outcome());
    assert!(
        ledger.find(ResourceKind::PublicIp, "ip-orphan").is_some(),
        "the verified address stays in memory for this process"
    );
}
