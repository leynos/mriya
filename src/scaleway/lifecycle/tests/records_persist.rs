//! Persistence-only create recording, exercised without HTTP.
//!
//! [`persist_created_server`] is the persistence half of create-time
//! recording: the caller resolves the root family through the provider query
//! and passes the result here, so these cases construct the resolved root
//! directly and assert the ledger, create-time evidence, and unresolved-root
//! error without starting a loopback API.

use crate::{
    ownership::{AllocationScope, Disposition, ResourceKind, ResourceLedger, StorageFamily},
    scaleway::lifecycle::{
        create::CreatedServer,
        records::{CreatedRoot, RecordCreateError, persist_created_server},
    },
};

/// A fresh in-memory ledger scoped to `fr-par-1`/`proj`.
fn ledger() -> ResourceLedger {
    ResourceLedger::in_memory(AllocationScope::new("fr-par-1", "proj"))
}

/// A created server carrying a routed dynamic public address.
fn server() -> CreatedServer {
    serde_json::from_value(serde_json::json!({
        "id": "srv-1",
        "state": "stopped",
        "public_ip": {"id": "ip-1", "address": "10.0.0.1", "dynamic": true}
    }))
    .expect("the created-server fixture should decode")
}

#[test]
fn a_resolved_root_is_recorded_with_its_family_and_reported_identifier() {
    let ledger = ledger();
    let server = server();
    let root = CreatedRoot::Resolved {
        volume_id: String::from("vol-root"),
        family: StorageFamily::Block,
    };

    persist_created_server(&server, "fr-par-1", root, &ledger)
        .expect("the in-memory journal accepts the record");

    let root_entry = ledger
        .find(ResourceKind::BlockVolume, "vol-root")
        .expect("the resolved root is recorded under its family");
    assert_eq!(root_entry.disposition, Disposition::Owned);
    assert_eq!(
        root_entry.resource.storage_family(),
        Some(StorageFamily::Block)
    );
    assert!(ledger.find(ResourceKind::Server, "srv-1").is_some());
    assert_eq!(
        ledger
            .find(ResourceKind::PublicIp, "ip-1")
            .map(|entry| entry.disposition),
        Some(Disposition::Owned)
    );
    assert_eq!(ledger.reported_root_id().as_deref(), Some("vol-root"));
}

#[test]
fn an_unresolved_root_records_the_server_and_reporting_evidence_before_failing() {
    let ledger = ledger();
    let server = server();
    let root = CreatedRoot::Unresolved {
        volume_id: String::from("vol-root"),
        reason: String::from("block volume read timed out"),
    };

    let error = persist_created_server(&server, "fr-par-1", root, &ledger)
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
fn an_absent_root_records_only_the_server() {
    let ledger = ledger();
    let server = server();

    persist_created_server(&server, "fr-par-1", CreatedRoot::Absent, &ledger)
        .expect("the in-memory journal accepts the record");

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
    let server = server();

    persist_created_server(&server, "fr-par-1", CreatedRoot::Unverified, &ledger)
        .expect("the in-memory journal accepts the record");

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
