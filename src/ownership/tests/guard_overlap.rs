//! Interaction of the unproven-root and unaccounted-address guards.
//!
//! Both guards can be recorded in one journal, and each can be resolved
//! separately. Resolving one must not clear the shared unknown-outcome flag
//! while the other guard still blocks cleanup and journal clearance; the flag
//! clears only after the last guard is gone.

use std::sync::Arc;

use rstest::rstest;

use super::{RecordingSink, scope};
use crate::ownership::{
    AllocationScope,
    ClearOutcome,
    CreateGuards,
    Disposition,
    LedgerSnapshot,
    ResourceLedger,
    ResourceRef,
    UnaccountedPublicAddress,
};

/// Writes a server with both guards and the unknown-outcome flag.
fn mark_both_guards(ledger: &ResourceLedger) {
    ledger
        .record_creation_with_guards_durable(
            vec![(ResourceRef::server("srv-1", "fr-par-1"), Disposition::Owned)],
            None,
            CreateGuards {
                root_unproven: true,
                unaccounted_public_addresses: vec![UnaccountedPublicAddress::identified("ip-1")],
            },
        )
        .expect("the in-memory ledger records both guards");
    ledger
        .mark_outcome_unknown()
        .expect("the in-memory ledger records the unknown outcome");
}

/// Returns the snapshot most recently accepted by `sink`.
fn latest(sink: &RecordingSink) -> LedgerSnapshot {
    sink.snapshots
        .lock()
        .expect("snapshots")
        .last()
        .cloned()
        .expect("at least one snapshot was persisted")
}

#[rstest]
fn resolving_a_root_keeps_the_unknown_outcome_while_an_address_guard_remains(
    scope: AllocationScope,
) {
    let sink = Arc::new(RecordingSink::default());
    let ledger = ResourceLedger::with_sink(scope, sink.clone());
    mark_both_guards(&ledger);

    ledger
        .resolve_unproven_root("vol-root")
        .expect("the verified root identifier is recorded");

    assert!(!ledger.has_unproven_root());
    assert!(ledger.has_unaccounted_public_addresses());
    assert!(
        ledger.has_unknown_outcome(),
        "the remaining address guard must keep the outcome unknown"
    );
    let snapshot = latest(&sink);
    assert!(!snapshot.root_unproven);
    assert!(snapshot.public_addresses_unaccounted);
    assert!(
        snapshot.outcome_unknown,
        "the persisted outcome must stay unknown while the address guard remains"
    );
    assert_eq!(ledger.clear_journal(), Ok(ClearOutcome::KeptUnknownOutcome));

    ledger
        .resolve_unaccounted_public_address("ip-1")
        .expect("the verified address is recorded");

    assert!(!ledger.has_unaccounted_public_addresses());
    assert!(!ledger.has_unknown_outcome());
    let after_snapshot = latest(&sink);
    assert_eq!(after_snapshot.unaccounted_public_addresses, Vec::new());
    assert!(!after_snapshot.outcome_unknown);
}

#[rstest]
fn settling_a_removed_root_keeps_the_unknown_outcome_while_an_address_guard_remains(
    scope: AllocationScope,
) {
    let sink = Arc::new(RecordingSink::default());
    let ledger = ResourceLedger::with_sink(scope, sink.clone());
    mark_both_guards(&ledger);

    ledger
        .settle_unproven_root_removed()
        .expect("the operator confirmed removal");

    assert!(!ledger.has_unproven_root());
    assert!(ledger.has_unaccounted_public_addresses());
    assert!(
        ledger.has_unknown_outcome(),
        "the remaining address guard must keep the outcome unknown"
    );
    let snapshot = latest(&sink);
    assert!(!snapshot.root_unproven);
    assert!(snapshot.public_addresses_unaccounted);
    assert!(snapshot.outcome_unknown);

    ledger
        .settle_unaccounted_public_addresses_removed()
        .expect("the operator confirmed address removal");

    assert!(!ledger.has_unaccounted_public_addresses());
    assert!(!ledger.has_unknown_outcome());
    let after_snapshot = latest(&sink);
    assert!(!after_snapshot.public_addresses_unaccounted);
    assert!(!after_snapshot.outcome_unknown);
}

#[rstest]
fn resolving_an_address_keeps_the_unknown_outcome_while_the_root_is_unproven(
    scope: AllocationScope,
) {
    let sink = Arc::new(RecordingSink::default());
    let ledger = ResourceLedger::with_sink(scope, sink.clone());
    mark_both_guards(&ledger);

    ledger
        .resolve_unaccounted_public_address("ip-1")
        .expect("the verified address is recorded");

    assert!(!ledger.has_unaccounted_public_addresses());
    assert!(ledger.has_unproven_root());
    assert!(
        ledger.has_unknown_outcome(),
        "the unproven root must keep the outcome unknown"
    );
    let snapshot = latest(&sink);
    assert!(!snapshot.public_addresses_unaccounted);
    assert!(snapshot.root_unproven);
    assert!(
        snapshot.outcome_unknown,
        "the persisted outcome must stay unknown while the root is unproven"
    );
    assert_eq!(ledger.clear_journal(), Ok(ClearOutcome::KeptUnknownOutcome));

    ledger
        .settle_unproven_root_removed()
        .expect("the operator confirmed root removal");

    assert!(!ledger.has_unproven_root());
    assert!(!ledger.has_unknown_outcome());
    let after_snapshot = latest(&sink);
    assert!(!after_snapshot.root_unproven);
    assert!(!after_snapshot.outcome_unknown);
}

#[rstest]
fn settling_removed_addresses_keeps_the_unknown_outcome_while_the_root_is_unproven(
    scope: AllocationScope,
) {
    let sink = Arc::new(RecordingSink::default());
    let ledger = ResourceLedger::with_sink(scope, sink.clone());
    mark_both_guards(&ledger);

    ledger
        .settle_unaccounted_public_addresses_removed()
        .expect("the operator confirmed address removal");

    assert!(!ledger.has_unaccounted_public_addresses());
    assert!(ledger.has_unproven_root());
    assert!(
        ledger.has_unknown_outcome(),
        "the unproven root must keep the outcome unknown"
    );
    let snapshot = latest(&sink);
    assert!(!snapshot.public_addresses_unaccounted);
    assert!(snapshot.root_unproven);
    assert!(snapshot.outcome_unknown);

    ledger
        .resolve_unproven_root("vol-root")
        .expect("the verified root identifier is recorded");

    assert!(!ledger.has_unproven_root());
    assert!(!ledger.has_unknown_outcome());
    let after_snapshot = latest(&sink);
    assert!(!after_snapshot.root_unproven);
    assert!(!after_snapshot.outcome_unknown);
}
