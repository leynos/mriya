//! Explicit operator resolutions for a journal whose create-time root is
//! unproven.
//!
//! The two mutators are the only exits from the unproven-root guard. Each must
//! persist its evidence in one snapshot, clear the unknown-outcome flag that
//! accompanied the unresolved allocation, and refuse contradictory input.

use std::sync::Arc;

use rstest::rstest;

use super::{RecordingSink, scope};
use crate::ownership::{AllocationScope, Disposition, ResourceKind, ResourceLedger, ResourceRef};

/// Writes a server and the unproven-root marker into `ledger`.
fn mark_unproven(ledger: &ResourceLedger) {
    ledger
        .record_unproven_creation_durable(vec![(
            ResourceRef::server("srv-1", "fr-par-1"),
            Disposition::Owned,
        )])
        .expect("the in-memory ledger records the marker");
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
fn resolving_a_root_records_the_identifier_and_clears_both_markers(scope: AllocationScope) {
    let sink = Arc::new(RecordingSink::default());
    let ledger = ResourceLedger::with_sink(scope, sink.clone());
    mark_unproven(&ledger);

    ledger
        .resolve_unproven_root("vol-root")
        .expect("the verified root identifier is recorded");

    assert_eq!(ledger.reported_root_id().as_deref(), Some("vol-root"));
    assert_eq!(
        ledger.durable_reported_root_id().as_deref(),
        Some("vol-root")
    );
    assert!(!ledger.has_unproven_root());
    assert!(!ledger.has_unknown_outcome());
    let snapshot = latest(&sink);
    assert_eq!(snapshot.reported_root_id.as_deref(), Some("vol-root"));
    assert!(!snapshot.root_unproven);
    assert!(!snapshot.outcome_unknown);
    assert!(
        snapshot
            .entries
            .iter()
            .any(|entry| entry.resource.matches(ResourceKind::Server, "srv-1")),
        "the server must stay recorded with the resolved root"
    );
}

#[rstest]
fn settling_a_removed_root_clears_both_markers_without_inventing_an_identifier(
    scope: AllocationScope,
) {
    let sink = Arc::new(RecordingSink::default());
    let ledger = ResourceLedger::with_sink(scope, sink.clone());
    mark_unproven(&ledger);

    ledger
        .settle_unproven_root_removed()
        .expect("the operator confirmed removal");

    assert_eq!(ledger.reported_root_id(), None);
    assert!(!ledger.has_unproven_root());
    assert!(!ledger.has_unknown_outcome());
    let snapshot = latest(&sink);
    assert_eq!(snapshot.reported_root_id, None);
    assert!(!snapshot.root_unproven);
    assert!(!snapshot.outcome_unknown);
}

#[rstest]
fn resolving_a_blank_identifier_is_refused(scope: AllocationScope) {
    let ledger = ResourceLedger::in_memory(scope);
    mark_unproven(&ledger);

    let error = ledger
        .resolve_unproven_root("   ")
        .expect_err("a blank identifier cannot be verified root evidence");

    assert!(error.message.contains("must not be blank"), "{error}");
    assert!(ledger.has_unproven_root());
    assert!(ledger.has_unknown_outcome());
}

#[rstest]
fn resolving_without_the_marker_is_refused(scope: AllocationScope) {
    let ledger = ResourceLedger::in_memory(scope);

    let error = ledger
        .resolve_unproven_root("vol-root")
        .expect_err("a settled journal needs no resolution");

    assert!(error.message.contains("does not carry"), "{error}");
    assert_eq!(ledger.reported_root_id(), None);
}

#[rstest]
fn resolving_a_conflicting_root_is_refused_and_the_existing_one_accepted(scope: AllocationScope) {
    let ledger = ResourceLedger::in_memory(scope);
    ledger
        .record_creation_durable(
            vec![(ResourceRef::server("srv-1", "fr-par-1"), Disposition::Owned)],
            Some("vol-recorded"),
        )
        .expect("the in-memory ledger records the root");
    ledger
        .mark_root_unproven()
        .expect("the in-memory ledger records the marker");

    let error = ledger
        .resolve_unproven_root("vol-other")
        .expect_err("two different roots for one server are contradictory");

    assert!(
        error.message.contains("already records root volume"),
        "{error}"
    );
    assert!(ledger.has_unproven_root());

    ledger
        .resolve_unproven_root("vol-recorded")
        .expect("matching the recorded root is accepted");
    assert_eq!(ledger.reported_root_id().as_deref(), Some("vol-recorded"));
    assert!(!ledger.has_unproven_root());
}

#[rstest]
fn a_failed_resolution_write_still_clears_the_in_memory_guard(scope: AllocationScope) {
    let sink = Arc::new(RecordingSink::default());
    let ledger = ResourceLedger::with_sink(scope, sink.clone());
    mark_unproven(&ledger);
    *sink.fail.lock().expect("fail flag") = true;

    let error = ledger
        .resolve_unproven_root("vol-root")
        .expect_err("the failing sink must report the write failure");

    assert_eq!(error.message, "disk full");
    assert!(!ledger.has_unproven_root());
    assert!(!ledger.has_unknown_outcome());
    assert_eq!(ledger.reported_root_id().as_deref(), Some("vol-root"));
}
