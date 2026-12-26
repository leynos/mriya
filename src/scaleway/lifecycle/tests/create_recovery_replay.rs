//! Journal replay for a create response with several unaccounted addresses.
//!
//! The create response reports two addresses whose allocation type could not
//! be read. Every entry must be persisted as borrowed with the guard, and a
//! replay must keep both unresolved until an operator resolves each one.
//! Resolving only one must leave the server undeleted and the second address
//! borrowed, while resolving both must let cleanup delete the server and
//! release an address that survived the server deletion.

use std::sync::Arc;

use anyhow::{Context, Result};
use rstest::rstest;

use super::{
    backend_fixture,
    cleanup_flow::cleanup_with,
    create_flow::{
        REQUEST_ZONE,
        catalogue_reply,
        empty_image_page,
        image_page,
        run_create_with_ledger,
    },
    create_flow_recovery::{empty_server_page, tagged_server_page},
    create_root_cancel::SnapshotSink,
    http_stub::Reply,
};
use crate::{
    bench::lifecycle::RecordingSink,
    ownership::{
        AllocationScope,
        Disposition,
        LedgerSink,
        ResourceKind,
        ResourceLedger,
        ResourceRef,
        UnaccountedPublicAddress,
    },
    scaleway::{ScalewayBackend, ScalewayBackendError},
};

/// The recorded create body with `entries` installed as its address list.
fn create_reply_with_addresses(entries: serde_json::Value) -> Result<Reply> {
    let mut body: serde_json::Value =
        serde_json::from_str(include_str!("fixtures/create-server-sbs-recorded.json"))
            .context("the recorded create fixture should be JSON")?;
    let server = body
        .pointer_mut("/server")
        .and_then(serde_json::Value::as_object_mut)
        .context("the recorded fixture should carry a server object")?;
    server.insert(String::from("public_ip"), serde_json::Value::Null);
    server.insert(String::from("public_ips"), entries);
    Ok(Reply::new(
        201,
        serde_json::to_string(&body).context("the recovered body should encode")?,
    ))
}

/// A server read carrying its attachment map and still reporting the second
/// address as dynamic.
fn server_with_root_read() -> Reply {
    Reply::new(
        200,
        serde_json::json!({
            "server": {
                "id": "srv-sbs-recorded",
                "zone": REQUEST_ZONE,
                "project": "proj",
                "state": "stopped",
                "volumes": {
                    "0": {
                        "id": "vol-sbs-root-recorded",
                        "volume_type": "sbs_volume",
                        "zone": REQUEST_ZONE
                    }
                },
                "public_ips": [
                    {"id": "ip-second", "address": "192.0.2.11", "dynamic": true}
                ]
            }
        })
        .to_string(),
    )
}

/// Confirms one address is absent from an identity-checked listing.
fn ip_absent_replies() -> Vec<Reply> {
    vec![
        Reply::new(404, String::from(r#"{"message":"not found"}"#)),
        Reply::new(200, String::from(r#"{"ips":[]}"#)),
    ]
}

/// Proves one address survived server deletion, releases it, and verifies its
/// absence.
fn ip_survives_and_released_replies(id: &str) -> Vec<Reply> {
    let present = serde_json::json!({
        "ip": {"id": id, "address": "192.0.2.11", "dynamic": true}
    })
    .to_string();
    vec![
        Reply::new(200, present),
        Reply::new(204, String::new()),
        Reply::new(404, String::from(r#"{"message":"not found"}"#)),
        Reply::new(200, String::from(r#"{"ips":[]}"#)),
    ]
}

/// The block root is confirmed absent through both its read and listing.
fn block_root_absent_replies() -> Vec<Reply> {
    vec![
        Reply::new(404, String::from(r#"{"message":"not found"}"#)),
        Reply::new(200, String::from(r#"{"volumes":[]}"#)),
    ]
}

/// Builds a snapshot from a create response reporting two addresses whose
/// allocation type could not be read.
async fn create_two_unaccounted_snapshot(
    backend: ScalewayBackend,
) -> Result<(crate::ownership::LedgerSnapshot, ResourceLedger)> {
    let journal = Arc::new(SnapshotSink::default());
    let ledger = ResourceLedger::with_sink(
        AllocationScope::new(REQUEST_ZONE, "proj"),
        Arc::clone(&journal) as Arc<dyn LedgerSink>,
    );
    let response = create_reply_with_addresses(serde_json::json!([
        {"id": "ip-orphan", "address": "192.0.2.10", "dynamic": "not-a-bool"},
        {"id": "ip-second", "address": "192.0.2.11", "dynamic": "not-a-bool"}
    ]))?;
    let replies = vec![
        catalogue_reply(),
        image_page(),
        empty_image_page(),
        response,
    ];
    let (result, requests, _events) = run_create_with_ledger(
        backend,
        ledger.clone(),
        replies,
        Arc::new(RecordingSink::default()),
    )
    .await?;
    let error = result.expect_err("unreadable address types must keep the create unresolved");
    assert!(
        matches!(error, ScalewayBackendError::AllocationOutcomeUnknown { .. }),
        "{error:?}"
    );
    assert!(
        !requests
            .iter()
            .any(|captured| captured.starts_with("DELETE ")),
        "no rollback delete may run while addresses are unaccounted for: {requests:?}"
    );
    assert_eq!(
        ledger.unaccounted_public_addresses(),
        vec![
            UnaccountedPublicAddress::identified("ip-orphan"),
            UnaccountedPublicAddress::identified("ip-second"),
        ]
    );
    for id in ["ip-orphan", "ip-second"] {
        assert_eq!(
            ledger
                .find(ResourceKind::PublicIp, id)
                .map(|entry| entry.disposition),
            Some(Disposition::Borrowed),
            "an unverified address type must stay borrowed"
        );
    }
    let snapshot = journal
        .latest()
        .context("the journal recorded the guarded snapshot")?;
    Ok((snapshot, ledger))
}

/// Scenario: a create response's `public_ips` field is not an array.
///
/// Invariant: recovery records an unknown-count entry rather than assuming one
/// address, a single verified identifier cannot resolve it, and the guard stays
/// set until an operator confirms removal.
#[rstest]
#[tokio::test]
async fn a_malformed_address_field_records_an_unknown_count(
    backend_fixture: ScalewayBackend,
) -> Result<()> {
    let journal = Arc::new(SnapshotSink::default());
    let ledger = ResourceLedger::with_sink(
        AllocationScope::new(REQUEST_ZONE, "proj"),
        Arc::clone(&journal) as Arc<dyn LedgerSink>,
    );
    let response = create_reply_with_addresses(serde_json::json!("not-an-array"))?;
    let replies = vec![
        catalogue_reply(),
        image_page(),
        empty_image_page(),
        response,
    ];
    let (result, requests, _events) = run_create_with_ledger(
        backend_fixture,
        ledger.clone(),
        replies,
        Arc::new(RecordingSink::default()),
    )
    .await?;
    let error = result.expect_err("a malformed address field must keep the create unresolved");
    assert!(
        matches!(error, ScalewayBackendError::AllocationOutcomeUnknown { .. }),
        "{error:?}"
    );
    assert!(
        !requests
            .iter()
            .any(|captured| captured.starts_with("DELETE ")),
        "no rollback delete may run while the address count is unknown: {requests:?}"
    );
    assert_eq!(
        ledger.unaccounted_public_addresses(),
        vec![UnaccountedPublicAddress::unknown_count()]
    );
    let snapshot = journal
        .latest()
        .context("the journal recorded the guarded snapshot")?;
    let replayed =
        ResourceLedger::with_tag(snapshot.scope.clone(), snapshot.allocation.clone(), None);
    replayed.restore_snapshot(snapshot)?;

    let refusal = replayed
        .resolve_unaccounted_public_address("ip-orphan")
        .expect_err("one identifier cannot resolve an unknown number of addresses");
    assert!(refusal.message.contains("unknown number"), "{refusal}");
    assert_eq!(
        replayed.unaccounted_public_addresses(),
        vec![UnaccountedPublicAddress::unknown_count()]
    );
    assert!(replayed.has_unaccounted_public_addresses());
    assert!(replayed.has_unknown_outcome());

    replayed
        .settle_unaccounted_public_addresses_removed()
        .expect("the operator confirmed removal");
    assert_eq!(replayed.unaccounted_public_addresses(), Vec::new());
    assert!(!replayed.has_unaccounted_public_addresses());
    assert!(!replayed.has_unknown_outcome());
    Ok(())
}

/// Scenario: a replayed guarded journal has one of two addresses resolved.
///
/// Invariant: the guard and unknown-outcome flag remain set, the server is
/// not deleted, the resolved owned address is released, and the unresolved
/// second address stays borrowed even though the server read reports it as
/// dynamic.
#[rstest]
#[tokio::test]
async fn a_partial_resolution_keeps_the_server_and_the_unproven_address(
    backend_fixture: ScalewayBackend,
) -> Result<()> {
    let (snapshot, _ledger) = create_two_unaccounted_snapshot(backend_fixture.clone()).await?;
    let replayed =
        ResourceLedger::with_tag(snapshot.scope.clone(), snapshot.allocation.clone(), None);
    replayed.restore_snapshot(snapshot)?;
    replayed
        .resolve_unaccounted_public_address("ip-orphan")
        .expect("the first verified address is recorded");

    let tag = replayed.tag().as_str().to_owned();
    let mut replies = vec![
        tagged_server_page(&tag, "srv-sbs-recorded"),
        empty_server_page(),
        server_with_root_read(),
    ];
    replies.extend(block_root_absent_replies());
    replies.extend(ip_absent_replies());

    let (result, requests) = cleanup_with(backend_fixture, &replayed, replies).await?;
    let failure = result.expect_err("the second unaccounted address blocks server deletion");
    assert!(
        failure.residual.iter().any(|residual| {
            residual.resource.id() == "srv-sbs-recorded"
                && residual
                    .cause
                    .contains("reported public address is unaccounted for")
        }),
        "{failure:?}"
    );
    assert!(
        !requests.iter().any(|request| request.starts_with("DELETE ")
            && request.contains("/servers/srv-sbs-recorded")),
        "the guarded server must not be deleted: {requests:?}"
    );
    assert!(
        requests
            .iter()
            .any(|request| request.starts_with("GET /instance/v1/zones/fr-par-2/ips/ip-orphan ")),
        "the resolved owned address is checked for release: {requests:?}"
    );
    assert!(
        !requests
            .iter()
            .any(|request| request.contains("/ips/ip-second")),
        "the unresolved borrowed address must not be probed or deleted: {requests:?}"
    );
    assert_eq!(
        replayed
            .find(ResourceKind::PublicIp, "ip-orphan")
            .map(|entry| entry.disposition),
        Some(Disposition::Owned),
        "the resolved address stays owned"
    );
    assert_eq!(
        replayed
            .find(ResourceKind::PublicIp, "ip-second")
            .map(|entry| entry.disposition),
        Some(Disposition::Borrowed),
        "a later server read reporting the address dynamic must not prove ownership"
    );
    assert_eq!(
        replayed.unaccounted_public_addresses(),
        vec![UnaccountedPublicAddress::identified("ip-second")]
    );
    assert!(replayed.has_unaccounted_public_addresses());
    assert!(replayed.has_unknown_outcome());
    Ok(())
}

/// Scenario: a replayed guarded journal resolves both addresses, and the
/// second survives server deletion.
///
/// Invariant: resolving every address clears the guard so cleanup deletes the
/// server and its root, then releases both owned addresses, including the one
/// the provider reports present after the server was deleted.
#[rstest]
#[tokio::test]
async fn resolving_every_address_releases_one_that_survives_server_deletion(
    backend_fixture: ScalewayBackend,
) -> Result<()> {
    let (snapshot, _ledger) = create_two_unaccounted_snapshot(backend_fixture.clone()).await?;
    let replayed =
        ResourceLedger::with_tag(snapshot.scope.clone(), snapshot.allocation.clone(), None);
    replayed.restore_snapshot(snapshot)?;
    replayed
        .resolve_unaccounted_public_address("ip-orphan")
        .expect("the first verified address is recorded");
    replayed
        .resolve_unaccounted_public_address("ip-second")
        .expect("the second verified address is recorded");
    assert!(!replayed.has_unaccounted_public_addresses());
    assert!(!replayed.has_unknown_outcome());

    let mut replies = vec![
        server_with_root_read(),
        server_with_root_read(),
        server_with_root_read(),
        server_with_root_read(),
        Reply::new(204, String::new()),
        Reply::new(404, String::from(r#"{"message":"not found"}"#)),
        empty_server_page(),
    ];
    replies.extend(block_root_absent_replies());
    replies.extend(ip_absent_replies());
    replies.extend(ip_survives_and_released_replies("ip-second"));

    let (result, requests) = cleanup_with(backend_fixture, &replayed, replies).await?;
    let report = result.expect("resolving every address lets cleanup delete the server");

    assert!(
        report
            .removed
            .contains(&ResourceRef::server("srv-sbs-recorded", REQUEST_ZONE))
    );
    assert!(
        report
            .removed
            .contains(&ResourceRef::public_ip("ip-second", REQUEST_ZONE, true)),
        "the surviving address must be released: {report:?}"
    );
    let delete_server = requests
        .iter()
        .position(|request| {
            request.starts_with("DELETE /instance/v1/zones/fr-par-2/servers/srv-sbs-recorded ")
        })
        .context("the server delete must be sent")?;
    let delete_second = requests
        .iter()
        .position(|request| {
            request.starts_with("DELETE /instance/v1/zones/fr-par-2/ips/ip-second ")
        })
        .context("the surviving address release must be sent")?;
    assert!(
        delete_server < delete_second,
        "the address survives the server delete and is released after it: {requests:?}"
    );
    Ok(())
}
