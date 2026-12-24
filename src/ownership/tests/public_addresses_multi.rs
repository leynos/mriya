//! Multi-address guard marking and operator settlement.
//!
//! These cases pin that every unaccounted address persists with the snapshot,
//! the guard stays set until the last entry is resolved, unresolved entries
//! keep their borrowed disposition, and only operator evidence clears the
//! guard and the unknown-outcome flag.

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
    UnaccountedPublicAddress,
};

/// Writes a guarded creation with two identified unaccounted addresses.
fn mark_two_addresses(ledger: &ResourceLedger) {
    let guards = vec![
        UnaccountedPublicAddress::identified("ip-orphan"),
        UnaccountedPublicAddress::identified("ip-second"),
    ];
    ledger
        .record_creation_with_guards_durable(
            vec![
                (ResourceRef::server("srv-1", "fr-par-1"), Disposition::Owned),
                (
                    ResourceRef::public_ip("ip-orphan", "fr-par-1", false),
                    Disposition::Borrowed,
                ),
                (
                    ResourceRef::public_ip("ip-second", "fr-par-1", false),
                    Disposition::Borrowed,
                ),
            ],
            None,
            CreateGuards {
                unaccounted_public_addresses: guards,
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

/// Returns the disposition recorded for `id`.
fn disposition(ledger: &ResourceLedger, id: &str) -> Option<Disposition> {
    ledger
        .find(ResourceKind::PublicIp, id)
        .map(|entry| entry.disposition)
}

#[rstest]
fn recording_every_unaccounted_address_persists_them_with_the_guard(scope: AllocationScope) {
    let sink = Arc::new(RecordingSink::default());
    let ledger = ResourceLedger::with_sink(scope, sink.clone());
    mark_two_addresses(&ledger);

    assert!(ledger.has_unaccounted_public_addresses());
    assert_eq!(
        ledger.unaccounted_public_addresses(),
        vec![
            UnaccountedPublicAddress::identified("ip-orphan"),
            UnaccountedPublicAddress::identified("ip-second"),
        ]
    );
    let snapshot = latest(&sink);
    assert!(snapshot.public_addresses_unaccounted);
    assert_eq!(
        snapshot.unaccounted_public_addresses,
        ledger.unaccounted_public_addresses()
    );
}

#[rstest]
fn recording_the_same_identified_address_twice_keeps_one_entry(scope: AllocationScope) {
    let ledger = ResourceLedger::in_memory(scope);
    let guard = UnaccountedPublicAddress::identified("ip-orphan");
    ledger
        .record_creation_with_guards_durable(
            vec![(ResourceRef::server("srv-1", "fr-par-1"), Disposition::Owned)],
            None,
            CreateGuards {
                unaccounted_public_addresses: vec![guard.clone()],
                ..CreateGuards::default()
            },
        )
        .expect("the in-memory ledger records the guard");
    ledger
        .record_creation_with_guards_durable(
            Vec::new(),
            None,
            CreateGuards {
                unaccounted_public_addresses: vec![
                    guard.clone(),
                    UnaccountedPublicAddress::unidentified(),
                ],
                ..CreateGuards::default()
            },
        )
        .expect("the in-memory ledger records the additional entry");

    assert_eq!(
        ledger.unaccounted_public_addresses(),
        vec![guard, UnaccountedPublicAddress::unidentified()]
    );
}

#[rstest]
fn settling_removed_addresses_clears_the_guard_and_unknown_outcome(scope: AllocationScope) {
    let sink = Arc::new(RecordingSink::default());
    let ledger = ResourceLedger::with_sink(scope, sink.clone());
    mark_two_addresses(&ledger);

    ledger
        .settle_unaccounted_public_addresses_removed()
        .expect("the operator confirmed removal");

    assert!(!ledger.has_unaccounted_public_addresses());
    assert!(!ledger.has_unknown_outcome());
    assert_eq!(ledger.unaccounted_public_addresses(), Vec::new());
    let snapshot = latest(&sink);
    assert!(!snapshot.public_addresses_unaccounted);
    assert!(!snapshot.outcome_unknown);
    assert_eq!(snapshot.unaccounted_public_addresses, Vec::new());
}

#[rstest]
fn resolving_the_first_of_two_addresses_keeps_the_guard(scope: AllocationScope) {
    let sink = Arc::new(RecordingSink::default());
    let ledger = ResourceLedger::with_sink(scope, sink.clone());
    mark_two_addresses(&ledger);

    ledger
        .resolve_unaccounted_public_address("ip-orphan")
        .expect("the verified address is recorded");

    assert_eq!(disposition(&ledger, "ip-orphan"), Some(Disposition::Owned));
    assert_eq!(
        ledger
            .find(ResourceKind::PublicIp, "ip-orphan")
            .and_then(|entry| entry.resource.ip_dynamic()),
        Some(true)
    );
    assert_eq!(
        disposition(&ledger, "ip-second"),
        Some(Disposition::Borrowed),
        "an unresolved address stays borrowed until its ownership is proven"
    );
    assert!(ledger.has_unaccounted_public_addresses());
    assert!(ledger.has_unknown_outcome());
    assert_eq!(
        ledger.unaccounted_public_addresses(),
        vec![UnaccountedPublicAddress::identified("ip-second")]
    );
    let snapshot = latest(&sink);
    assert!(snapshot.public_addresses_unaccounted);
    assert!(snapshot.outcome_unknown);
    assert_eq!(
        snapshot.unaccounted_public_addresses,
        vec![UnaccountedPublicAddress::identified("ip-second")]
    );
}

#[rstest]
fn resolving_every_address_clears_the_guard_and_unknown_outcome(scope: AllocationScope) {
    let sink = Arc::new(RecordingSink::default());
    let ledger = ResourceLedger::with_sink(scope, sink.clone());
    mark_two_addresses(&ledger);

    ledger
        .resolve_unaccounted_public_address("ip-orphan")
        .expect("the first verified address is recorded");
    ledger
        .resolve_unaccounted_public_address("ip-second")
        .expect("the second verified address is recorded");

    for id in ["ip-orphan", "ip-second"] {
        assert_eq!(disposition(&ledger, id), Some(Disposition::Owned));
        assert_eq!(
            ledger
                .find(ResourceKind::PublicIp, id)
                .and_then(|entry| entry.resource.ip_dynamic()),
            Some(true)
        );
    }
    assert!(!ledger.has_unaccounted_public_addresses());
    assert!(!ledger.has_unknown_outcome());
    assert_eq!(ledger.unaccounted_public_addresses(), Vec::new());
    let snapshot = latest(&sink);
    assert!(!snapshot.public_addresses_unaccounted);
    assert!(!snapshot.outcome_unknown);
    assert_eq!(snapshot.unaccounted_public_addresses, Vec::new());
}

#[rstest]
fn resolving_the_same_address_twice_is_idempotent_after_the_last_guard_clears(
    scope: AllocationScope,
) {
    let ledger = ResourceLedger::in_memory(scope);
    mark_two_addresses(&ledger);
    ledger
        .resolve_unaccounted_public_address("ip-orphan")
        .expect("the first verified address is recorded");
    ledger
        .resolve_unaccounted_public_address("ip-second")
        .expect("the second verified address is recorded");

    let error = ledger
        .resolve_unaccounted_public_address("ip-second")
        .expect_err("a settled journal no longer carries the guard");

    assert!(error.message.contains("does not carry"), "{error}");
    assert_eq!(disposition(&ledger, "ip-orphan"), Some(Disposition::Owned));
    assert_eq!(disposition(&ledger, "ip-second"), Some(Disposition::Owned));
}

#[rstest]
fn resolving_an_unlisted_address_is_refused_and_keeps_the_guard(scope: AllocationScope) {
    let ledger = ResourceLedger::in_memory(scope);
    mark_two_addresses(&ledger);

    let error = ledger
        .resolve_unaccounted_public_address("ip-unknown")
        .expect_err("an address the journal did not list cannot be resolved");

    assert!(error.message.contains("does not list"), "{error}");
    assert_eq!(disposition(&ledger, "ip-unknown"), None);
    assert_eq!(
        disposition(&ledger, "ip-orphan"),
        Some(Disposition::Borrowed)
    );
    assert_eq!(
        disposition(&ledger, "ip-second"),
        Some(Disposition::Borrowed)
    );
    assert!(ledger.has_unaccounted_public_addresses());
    assert!(ledger.has_unknown_outcome());
}

#[rstest]
fn a_verified_identifier_resolves_an_unidentified_entry(scope: AllocationScope) {
    let ledger = ResourceLedger::in_memory(scope);
    ledger
        .record_creation_with_guards_durable(
            vec![(
                ResourceRef::public_ip("ip-orphan", "fr-par-1", false),
                Disposition::Borrowed,
            )],
            None,
            CreateGuards {
                unaccounted_public_addresses: vec![UnaccountedPublicAddress::unidentified()],
                ..CreateGuards::default()
            },
        )
        .expect("the in-memory ledger records the unidentified entry");

    ledger
        .resolve_unaccounted_public_address("ip-orphan")
        .expect("the operator verified the unidentified address");

    assert_eq!(disposition(&ledger, "ip-orphan"), Some(Disposition::Owned));
    assert!(!ledger.has_unaccounted_public_addresses());
    assert_eq!(ledger.unaccounted_public_addresses(), Vec::new());
}

#[rstest]
fn resolving_a_blank_address_is_refused(scope: AllocationScope) {
    let ledger = ResourceLedger::in_memory(scope);
    mark_two_addresses(&ledger);

    let error = ledger
        .resolve_unaccounted_public_address("   ")
        .expect_err("a blank identifier cannot be verified address evidence");

    assert!(error.message.contains("must not be blank"), "{error}");
    assert!(ledger.has_unaccounted_public_addresses());
    assert!(ledger.has_unknown_outcome());
}

#[rstest]
fn a_failed_address_resolution_write_still_keeps_the_in_memory_change(scope: AllocationScope) {
    let sink = Arc::new(RecordingSink::default());
    let ledger = ResourceLedger::with_sink(scope, sink.clone());
    mark_two_addresses(&ledger);
    *sink.fail.lock().expect("fail flag") = true;

    let error = ledger
        .resolve_unaccounted_public_address("ip-orphan")
        .expect_err("the failing sink must report the write failure");

    assert_eq!(error.message, "disk full");
    assert_eq!(disposition(&ledger, "ip-orphan"), Some(Disposition::Owned));
    assert_eq!(
        disposition(&ledger, "ip-second"),
        Some(Disposition::Borrowed),
        "the unresolved address remains borrowed"
    );
    assert!(
        ledger.has_unaccounted_public_addresses(),
        "the guard must remain until the second address is resolved"
    );
    assert_eq!(
        ledger.unaccounted_public_addresses(),
        vec![UnaccountedPublicAddress::identified("ip-second")]
    );
}

#[rstest]
fn resolving_an_address_again_is_idempotent_while_another_entry_remains(scope: AllocationScope) {
    let ledger = ResourceLedger::in_memory(scope);
    mark_two_addresses(&ledger);
    ledger
        .resolve_unaccounted_public_address("ip-orphan")
        .expect("the first verified address is recorded");

    ledger
        .resolve_unaccounted_public_address("ip-orphan")
        .expect("repeating the same identifier is a no-op while the guard remains");

    assert_eq!(disposition(&ledger, "ip-orphan"), Some(Disposition::Owned));
    assert_eq!(
        disposition(&ledger, "ip-second"),
        Some(Disposition::Borrowed)
    );
    assert!(ledger.has_unaccounted_public_addresses());
    assert_eq!(
        ledger.unaccounted_public_addresses(),
        vec![UnaccountedPublicAddress::identified("ip-second")]
    );
}

#[rstest]
fn a_mixed_identified_and_unidentified_guard_needs_each_entry_resolved(scope: AllocationScope) {
    let ledger = ResourceLedger::in_memory(scope);
    ledger
        .record_creation_with_guards_durable(
            vec![
                (
                    ResourceRef::public_ip("ip-orphan", "fr-par-1", false),
                    Disposition::Borrowed,
                ),
                (
                    ResourceRef::public_ip("ip-second", "fr-par-1", false),
                    Disposition::Borrowed,
                ),
            ],
            None,
            CreateGuards {
                unaccounted_public_addresses: vec![
                    UnaccountedPublicAddress::identified("ip-orphan"),
                    UnaccountedPublicAddress::unidentified(),
                ],
                ..CreateGuards::default()
            },
        )
        .expect("the in-memory ledger records the mixed guard");
    ledger
        .mark_outcome_unknown()
        .expect("the in-memory ledger records the unknown outcome");

    ledger
        .resolve_unaccounted_public_address("ip-orphan")
        .expect("the identified entry is resolved");
    assert!(ledger.has_unaccounted_public_addresses());
    assert_eq!(
        ledger.unaccounted_public_addresses(),
        vec![UnaccountedPublicAddress::unidentified()]
    );

    ledger
        .resolve_unaccounted_public_address("ip-second")
        .expect("the operator verified the unidentified entry");

    assert_eq!(disposition(&ledger, "ip-second"), Some(Disposition::Owned));
    assert!(!ledger.has_unaccounted_public_addresses());
    assert!(!ledger.has_unknown_outcome());
}
