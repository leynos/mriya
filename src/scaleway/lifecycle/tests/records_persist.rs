//! Two-phase create recording, exercised without HTTP.
//!
//! [`persist_created_server`] runs before the provider lookup that resolves the
//! root family, recording the server, its address, and the create-reported
//! root identifier, or the unproven-root marker when the response reported no
//! usable root. [`record_created_root`] runs after the lookup and records the
//! volume under its family or reports it unresolved. These cases construct each
//! phase's result directly and assert the ledger, create-time evidence, and
//! unresolved-root errors without starting a loopback API.

use crate::{
    ownership::{AllocationScope, Disposition, ResourceKind, ResourceLedger, StorageFamily},
    scaleway::lifecycle::{
        create::CreatedServer,
        records::{
            CreatedRoot,
            RecordCreateError,
            created_root,
            persist_created_server,
            record_created_root,
        },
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

/// A decoded create response that omits the root volume.
fn server_without_root() -> CreatedServer {
    let mut server: CreatedServer = serde_json::from_value(serde_json::json!({
        "id": "srv-1",
        "state": "stopped"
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
fn an_omitted_root_marks_the_create_unproven_and_is_rejected() {
    let ledger = ledger();
    let server = server_without_root();

    persist_server(&server, &ledger);
    assert!(ledger.find(ResourceKind::Server, "srv-1").is_some());
    assert!(
        ledger.has_unproven_root(),
        "a response without a usable root cannot prove which volume to remove"
    );
    assert_eq!(
        ledger.reported_root_id(),
        None,
        "an omitted root must not invent a root identifier"
    );

    let error = record_created_root(
        CreatedRoot::Unproven {
            reason: String::from("the create response reported no usable root volume"),
        },
        "fr-par-1",
        &ledger,
    )
    .expect_err("an unproven root blocks create settlement");
    assert!(
        matches!(error, RecordCreateError::UnprovenRoot { ref reason } if reason.contains("no usable root")),
        "{error}"
    );
    assert!(ledger.has_unproven_root());
}

#[tokio::test]
async fn an_omitted_root_response_is_classified_unproven() {
    let server = server_without_root();
    let scope = AllocationScope::new("fr-par-1", "proj");

    let root = created_root(&super::backend_fixture(), &scope, &server).await;

    assert!(
        matches!(root, CreatedRoot::Unproven { ref reason } if reason.contains("no usable root")),
        "a create response without a usable root must be unproven"
    );
}

#[test]
fn an_absent_confirmed_root_keeps_the_server_without_a_volume_entry() {
    let ledger = ledger();
    let server = server();
    persist_server(&server, &ledger);
    record_created_root(CreatedRoot::Absent, "fr-par-1", &ledger)
        .expect("a confirmed absent root needs no second write");

    assert!(ledger.find(ResourceKind::Server, "srv-1").is_some());
    assert_eq!(ledger.reported_root_id().as_deref(), Some("vol-root"));
    assert!(!ledger.has_unproven_root());
    assert!(
        ledger
            .find(ResourceKind::InstanceVolume, "vol-root")
            .is_none()
            && ledger.find(ResourceKind::BlockVolume, "vol-root").is_none(),
        "an absent root still records no volume entry"
    );
}

#[test]
fn a_tag_recovered_server_marks_the_create_unproven_and_is_rejected() {
    let ledger = ledger();
    let server = observed_server();

    persist_server(&server, &ledger);
    assert!(
        ledger.has_unproven_root(),
        "a refreshed observation is not create-time root evidence"
    );
    assert_eq!(
        ledger.reported_root_id(),
        None,
        "a later observation must not invent create-time root evidence"
    );

    let error = record_created_root(
        CreatedRoot::Unproven {
            reason: String::from("recovered by tag"),
        },
        "fr-par-1",
        &ledger,
    )
    .expect_err("a tag-recovered root stays unresolved");
    assert!(
        matches!(error, RecordCreateError::UnprovenRoot { .. }),
        "{error}"
    );
    assert!(ledger.find(ResourceKind::Server, "srv-1").is_some());
    assert!(
        ledger
            .find(ResourceKind::InstanceVolume, "vol-root")
            .is_none()
            && ledger.find(ResourceKind::BlockVolume, "vol-root").is_none()
    );
}

#[test]
fn the_first_phase_records_every_reported_ip_from_both_fields() {
    let ledger = ledger();
    let mut server: CreatedServer = serde_json::from_value(serde_json::json!({
        "id": "srv-1",
        "state": "stopped",
        "public_ip": {"id": "ip-legacy", "address": "10.0.0.1", "dynamic": true},
        "public_ips": [
            {"id": "ip-list", "address": "10.0.0.2", "dynamic": true},
            {"id": "ip-static", "address": "10.0.0.3", "dynamic": false},
            {"id": "ip-legacy", "address": "10.0.0.1", "dynamic": true},
            {"id": "  ", "address": "10.0.0.4", "dynamic": true}
        ],
        "volumes": {
            "0": {"id": "vol-root", "volume_type": "l_ssd", "boot": true}
        }
    }))
    .expect("the created-server fixture should decode");
    server.from_create_response = true;

    persist_server(&server, &ledger);

    assert_eq!(ledger.entries_of(ResourceKind::PublicIp).len(), 3);
    assert_eq!(
        ledger
            .find(ResourceKind::PublicIp, "ip-legacy")
            .map(|entry| entry.disposition),
        Some(Disposition::Owned)
    );
    assert_eq!(
        ledger
            .find(ResourceKind::PublicIp, "ip-list")
            .map(|entry| entry.disposition),
        Some(Disposition::Owned)
    );
    assert_eq!(
        ledger
            .find(ResourceKind::PublicIp, "ip-static")
            .map(|entry| entry.disposition),
        Some(Disposition::Borrowed),
        "a static address keeps the classification the unrecorded path uses"
    );
    assert!(
        ledger.find(ResourceKind::PublicIp, "  ").is_none(),
        "a blank identifier cannot name an allocation cleanup could release"
    );
    assert!(
        ledger.has_unaccounted_public_addresses(),
        "a blank identifier must set the address-uncertainty guard"
    );
}

#[test]
fn an_unknown_address_type_is_recorded_as_borrowed_and_sets_the_guard() {
    let ledger = ledger();
    let mut server: CreatedServer = serde_json::from_value(serde_json::json!({
        "id": "srv-1",
        "state": "stopped",
        "public_ips": [
            {"id": "ip-unknown", "address": "10.0.0.5"}
        ],
        "volumes": {
            "0": {"id": "vol-root", "volume_type": "l_ssd", "boot": true}
        }
    }))
    .expect("the created-server fixture should decode");
    server.from_create_response = true;

    persist_server(&server, &ledger);

    assert_eq!(
        ledger
            .find(ResourceKind::PublicIp, "ip-unknown")
            .map(|entry| entry.disposition),
        Some(Disposition::Borrowed),
        "an unknown allocation type must not be recorded as owned"
    );
    assert!(
        ledger.has_unaccounted_public_addresses(),
        "an unknown allocation type must set the address-uncertainty guard"
    );
}

#[test]
fn a_blank_decoded_address_identifier_sets_the_guard() {
    let ledger = ledger();
    let mut server: CreatedServer = serde_json::from_value(serde_json::json!({
        "id": "srv-1",
        "state": "stopped",
        "public_ips": [
            {"id": "", "address": "10.0.0.6", "dynamic": true}
        ],
        "volumes": {
            "0": {"id": "vol-root", "volume_type": "l_ssd", "boot": true}
        }
    }))
    .expect("the created-server fixture should decode");
    server.from_create_response = true;

    persist_server(&server, &ledger);

    assert!(
        ledger.has_unaccounted_public_addresses(),
        "a decoded entry without a usable identifier must set the guard"
    );
}
