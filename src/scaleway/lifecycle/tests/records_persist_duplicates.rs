//! Reconciliation of duplicate public-address metadata in a create response.
//!
//! A create response can report the same address identifier in both its list
//! and legacy single field. The two reports can disagree about the allocation
//! type, or one can omit it. Ownership must not depend on which field appears
//! first: an address is recorded as owned only when every report proves it
//! dynamic, and an unresolved or contradicting report keeps it borrowed and
//! unaccounted.

use rstest::rstest;

use crate::{
    ownership::{
        AllocationScope,
        Disposition,
        ResourceKind,
        ResourceLedger,
        UnaccountedPublicAddress,
    },
    scaleway::lifecycle::{create::CreatedServer, records::persist_created_server},
};

/// A fresh in-memory ledger scoped to `fr-par-1`/`proj`.
fn ledger() -> ResourceLedger {
    ResourceLedger::in_memory(AllocationScope::new("fr-par-1", "proj"))
}

/// A decoded create response reporting `single` as its legacy address and
/// `list` as its address list.
fn server_with(single: &serde_json::Value, list: &serde_json::Value) -> CreatedServer {
    let mut server: CreatedServer = serde_json::from_value(serde_json::json!({
        "id": "srv-1",
        "state": "stopped",
        "public_ip": single.clone(),
        "public_ips": list.clone(),
        "volumes": {
            "0": {"id": "vol-root", "volume_type": "l_ssd", "boot": true}
        }
    }))
    .expect("the created-server fixture should decode");
    server.from_create_response = true;
    server
}

/// Asserts `ip-dup` is recorded as borrowed, unaccounted, and guarded.
fn assert_unproven_duplicate(ledger: &ResourceLedger) {
    assert_eq!(
        ledger
            .find(ResourceKind::PublicIp, "ip-dup")
            .map(|entry| entry.disposition),
        Some(Disposition::Borrowed),
        "a duplicate address whose type is not proven must stay borrowed"
    );
    assert_eq!(
        ledger.unaccounted_public_addresses(),
        vec![UnaccountedPublicAddress::identified("ip-dup")],
        "the duplicate address must be listed once as unaccounted"
    );
    assert!(
        ledger.has_unaccounted_public_addresses(),
        "the unproven duplicate must set the address-uncertainty guard"
    );
}

/// Scenario: the legacy field omits `dynamic` while the list reports it as
/// dynamic, and the reverse field order reports the same identifier.
///
/// Invariant: in both field orders the address stays borrowed and unaccounted.
#[rstest]
#[case::list_dynamic_legacy_untyped(
    serde_json::json!({"id": "ip-dup", "address": "10.0.0.1"}),
    serde_json::json!([{"id": "ip-dup", "address": "10.0.0.1", "dynamic": true}])
)]
#[case::list_untyped_legacy_dynamic(
    serde_json::json!({"id": "ip-dup", "address": "10.0.0.1", "dynamic": true}),
    serde_json::json!([{"id": "ip-dup", "address": "10.0.0.1"}])
)]
fn a_duplicate_missing_its_type_stays_borrowed_in_both_field_orders(
    #[case] single: serde_json::Value,
    #[case] list: serde_json::Value,
) {
    let ledger = ledger();
    let server = server_with(&single, &list);

    persist_created_server(&server, "fr-par-1", &ledger)
        .expect("the in-memory journal accepts the server record");

    assert_unproven_duplicate(&ledger);
}

/// Scenario: the two fields contradict each other about `dynamic`, in both
/// field orders.
///
/// Invariant: neither report decides ownership, so the address stays borrowed
/// and unaccounted.
#[rstest]
#[case::list_dynamic_legacy_static(
    serde_json::json!({"id": "ip-dup", "address": "10.0.0.1", "dynamic": false}),
    serde_json::json!([{"id": "ip-dup", "address": "10.0.0.1", "dynamic": true}])
)]
#[case::list_static_legacy_dynamic(
    serde_json::json!({"id": "ip-dup", "address": "10.0.0.1", "dynamic": true}),
    serde_json::json!([{"id": "ip-dup", "address": "10.0.0.1", "dynamic": false}])
)]
fn contradicting_duplicate_types_stay_borrowed_in_both_field_orders(
    #[case] single: serde_json::Value,
    #[case] list: serde_json::Value,
) {
    let ledger = ledger();
    let server = server_with(&single, &list);

    persist_created_server(&server, "fr-par-1", &ledger)
        .expect("the in-memory journal accepts the server record");

    assert_unproven_duplicate(&ledger);
}

/// Scenario: both fields agree on the same allocation type.
///
/// Invariant: an agreed dynamic address is owned with no guard, and an agreed
/// static address is borrowed without the guard, each recorded once.
#[rstest]
#[case::dynamic(true, Disposition::Owned)]
#[case::stat(false, Disposition::Borrowed)]
fn an_agreed_duplicate_type_is_recorded_once(#[case] dynamic: bool, #[case] expected: Disposition) {
    let ledger = ledger();
    let report = serde_json::json!({"id": "ip-dup", "address": "10.0.0.1", "dynamic": dynamic});
    let server = server_with(&report, &serde_json::json!([report]));

    persist_created_server(&server, "fr-par-1", &ledger)
        .expect("the in-memory journal accepts the server record");

    assert_eq!(ledger.entries_of(ResourceKind::PublicIp).len(), 1);
    assert_eq!(
        ledger
            .find(ResourceKind::PublicIp, "ip-dup")
            .map(|entry| entry.disposition),
        Some(expected)
    );
    assert!(!ledger.has_unaccounted_public_addresses());
    assert_eq!(ledger.unaccounted_public_addresses(), Vec::new());
}
