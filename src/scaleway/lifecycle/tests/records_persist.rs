//! Two-phase create recording, exercised without HTTP.
//!
//! [`persist_created_server`] runs before the provider lookup that resolves the
//! root family, recording the server, its address, and the create-reported
//! root identifier. [`record_created_root`] runs after the lookup and records
//! the volume under its family or reports it unresolved. These cases construct
//! each phase's result directly and assert the ledger, create-time evidence,
//! and unresolved-root error without starting a loopback API.

use crate::{
    ownership::{AllocationScope, Disposition, ResourceKind, ResourceLedger, StorageFamily},
    scaleway::lifecycle::{
        create::CreatedServer,
        records::{CreatedRoot, RecordCreateError, persist_created_server, record_created_root},
    },
};

/// A fresh in-memory ledger scoped to `fr-par-1`/`proj`.
fn ledger() -> ResourceLedger {
    ResourceLedger::in_memory(AllocationScope::new("fr-par-1", "proj"))
}

/// A create response naming server `srv-1`, address `ip-1`, and root `vol-root`.
fn server() -> CreatedServer {
    let mut server: CreatedServer = serde_json::from_value(serde_json::json!({
        "id": "srv-1",
        "state": "stopped",
        "public_ip": {"id": "ip-1", "address": "10.0.0.1", "dynamic": true},
        "volumes": {
            "0": {"id": "vol-root", "volume_type": "l_ssd", "boot": true}
        }
    }))
    .expect("the created-server fixture should decode");
    server.from_create_response = true;
    server
}

/// A refreshed server observation carrying no create-time root evidence.
fn observed_server() -> CreatedServer {
    let mut server = server();
    server.from_create_response = false;
    server
}

/// Records the first phase for `server`.
fn persist_server(server: &CreatedServer, ledger: &ResourceLedger) {
    persist_created_server(server, "fr-par-1", ledger)
        .expect("the in-memory journal accepts the server record");
}

#[test]
fn the_first_phase_records_the_server_address_and_reported_root_before_resolution() {
    let ledger = ledger();
    let server = server();

    persist_server(&server, &ledger);

    assert!(ledger.find(ResourceKind::Server, "srv-1").is_some());
    assert_eq!(ledger.reported_root_id().as_deref(), Some("vol-root"));
    assert_eq!(
        ledger
            .find(ResourceKind::PublicIp, "ip-1")
            .map(|entry| entry.disposition),
        Some(Disposition::Owned)
    );
    assert!(
        ledger
            .find(ResourceKind::InstanceVolume, "vol-root")
            .is_none()
            && ledger.find(ResourceKind::BlockVolume, "vol-root").is_none(),
        "the first phase must not guess a volume family"
    );
}

#[test]
fn a_resolved_root_is_recorded_with_its_family_after_the_first_phase() {
    let ledger = ledger();
    let server = server();
    persist_server(&server, &ledger);
    let root = CreatedRoot::Resolved {
        volume_id: String::from("vol-root"),
        family: StorageFamily::Block,
    };

    record_created_root(root, "fr-par-1", &ledger)
        .expect("the in-memory journal accepts the root record");

    let root_entry = ledger
        .find(ResourceKind::BlockVolume, "vol-root")
        .expect("the resolved root is recorded under its family");
    assert_eq!(root_entry.disposition, Disposition::Owned);
    assert_eq!(
        root_entry.resource.storage_family(),
        Some(StorageFamily::Block)
    );
    assert!(ledger.find(ResourceKind::Server, "srv-1").is_some());
    assert_eq!(ledger.reported_root_id().as_deref(), Some("vol-root"));
}

#[test]
fn an_unresolved_root_keeps_the_first_phase_evidence_before_failing() {
    let ledger = ledger();
    let server = server();
    persist_server(&server, &ledger);
    let root = CreatedRoot::Unresolved {
        volume_id: String::from("vol-root"),
        reason: String::from("block volume read timed out"),
    };

    let error = record_created_root(root, "fr-par-1", &ledger)
        .expect_err("an unresolved root is reported after recording");

    assert!(
        matches!(
            error,
            RecordCreateError::UnresolvedRootFamily { ref volume_id, .. } if volume_id == "vol-root"
        ),
        "{error}"
    );
    assert!(
        ledger.find(ResourceKind::Server, "srv-1").is_some(),
        "the server is still recorded"
    );
    assert_eq!(ledger.reported_root_id().as_deref(), Some("vol-root"));
    assert_eq!(
        ledger
            .find(ResourceKind::PublicIp, "ip-1")
            .map(|entry| entry.disposition),
        Some(Disposition::Owned)
    );
}

#[test]
fn an_unresolved_root_adds_its_identifier_when_the_first_phase_did_not() {
    let ledger = ledger();
    let root = CreatedRoot::Unresolved {
        volume_id: String::from("vol-standalone"),
        reason: String::from("both reads failed"),
    };

    let error = record_created_root(root, "fr-par-1", &ledger)
        .expect_err("the unresolved root is reported");

    assert!(
        matches!(error, RecordCreateError::UnresolvedRootFamily { .. }),
        "{error}"
    );
    assert_eq!(
        ledger.reported_root_id().as_deref(),
        Some("vol-standalone"),
        "the unresolved identifier is still durable evidence"
    );
}

#[test]
fn an_absent_root_records_only_the_server() {
    let ledger = ledger();
    let mut server: CreatedServer = serde_json::from_value(serde_json::json!({
        "id": "srv-1",
        "state": "stopped"
    }))
    .expect("the created-server fixture should decode");
    server.from_create_response = true;

    persist_server(&server, &ledger);
    record_created_root(CreatedRoot::Absent, "fr-par-1", &ledger)
        .expect("an absent root needs no second write");

    assert!(ledger.find(ResourceKind::Server, "srv-1").is_some());
    assert_eq!(ledger.reported_root_id(), None);
    assert!(
        ledger
            .find(ResourceKind::InstanceVolume, "vol-root")
            .is_none()
    );
    assert!(ledger.find(ResourceKind::BlockVolume, "vol-root").is_none());
}

#[test]
fn an_unverified_root_records_only_the_server_without_root_evidence() {
    let ledger = ledger();
    let server = observed_server();

    persist_server(&server, &ledger);
    record_created_root(CreatedRoot::Unverified, "fr-par-1", &ledger)
        .expect("an unverified root needs no second write");

    assert!(ledger.find(ResourceKind::Server, "srv-1").is_some());
    assert_eq!(
        ledger.reported_root_id(),
        None,
        "a later observation must not invent create-time root evidence"
    );
    assert!(
        ledger
            .find(ResourceKind::InstanceVolume, "vol-root")
            .is_none()
    );
    assert!(ledger.find(ResourceKind::BlockVolume, "vol-root").is_none());
}
