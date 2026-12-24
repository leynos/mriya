//! Persistence of multiple unaccounted public addresses.
//!
//! A create response can report more than one address whose allocation type is
//! absent. Each must be recorded as borrowed and listed in the guard so the
//! guard clears only after every entry is resolved.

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

/// Scenario: two addresses lack an allocation type while a third names a
/// dynamic one.
///
/// Invariant: both untyped addresses are listed as unaccounted and recorded
/// as borrowed, while the typed dynamic address is owned.
#[test]
fn the_first_phase_records_every_untyped_address_as_unaccounted() {
    let ledger = ledger();
    let mut server: CreatedServer = serde_json::from_value(serde_json::json!({
        "id": "srv-1",
        "state": "stopped",
        "public_ips": [
            {"id": "ip-first", "address": "10.0.0.1"},
            {"id": "ip-second", "address": "10.0.0.2"},
            {"id": "ip-known", "address": "10.0.0.3", "dynamic": true}
        ],
        "volumes": {
            "0": {"id": "vol-root", "volume_type": "l_ssd", "boot": true}
        }
    }))
    .expect("the created-server fixture should decode");
    server.from_create_response = true;

    persist_created_server(&server, "fr-par-1", &ledger)
        .expect("the in-memory journal accepts the server record");

    assert_eq!(
        ledger.unaccounted_public_addresses(),
        vec![
            UnaccountedPublicAddress::identified("ip-first"),
            UnaccountedPublicAddress::identified("ip-second"),
        ]
    );
    for id in ["ip-first", "ip-second"] {
        assert_eq!(
            ledger
                .find(ResourceKind::PublicIp, id)
                .map(|entry| entry.disposition),
            Some(Disposition::Borrowed),
            "an untyped address {id} must stay borrowed until resolved"
        );
    }
    assert_eq!(
        ledger
            .find(ResourceKind::PublicIp, "ip-known")
            .map(|entry| entry.disposition),
        Some(Disposition::Owned)
    );
}
