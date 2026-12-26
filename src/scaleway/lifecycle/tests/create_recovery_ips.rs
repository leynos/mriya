//! Production-path recovery of public-address lists in unreadable creates.
//!
//! These cases drive the real `Backend::create` and `Backend::cleanup` entry
//! points for a create response whose public-address list mixes valid and
//! malformed entries. Valid identifiers must reach the journal before a
//! rollback delete so cleanup can release an address that survives server
//! deletion; an entry with no usable identifier, or with an allocation type
//! that cannot be verified, must keep the allocation unresolved and block
//! server deletion through cleanup and journal replay.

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
        request_ledger,
        run_create_with_ledger,
    },
    create_flow_recovery::{empty_server_page, server_read, tagged_server_page, verified_absent},
    create_root_cancel::SnapshotSink,
    http_stub::Reply,
};
use crate::{
    bench::lifecycle::RecordingSink,
    cleanup::{CleanupFailure, CleanupReport},
    ownership::{
        AllocationScope,
        Disposition,
        LedgerSink,
        PendingCreate,
        ResourceKind,
        ResourceLedger,
        ResourceRef,
        UnaccountedPublicAddress,
    },
    scaleway::{ScalewayBackend, ScalewayBackendError},
};

/// The recorded create body with its legacy address cleared and `entries`
/// installed as the public-address list.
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

/// The cleanup replies for a create that already deleted its server and left
/// `ids` surviving as owned addresses.
fn cleanup_replies(tag: &str, ids: &[&str]) -> Vec<Reply> {
    let mut replies = vec![
        tagged_server_page(tag, "srv-sbs-recorded"),
        empty_server_page(),
        Reply::new(404, String::from(r#"{"message":"not found"}"#)),
        empty_server_page(),
        Reply::new(404, String::from(r#"{"message":"not found"}"#)),
        Reply::new(200, String::from(r#"{"volumes":[]}"#)),
    ];
    for id in ids {
        replies.extend(ip_cleanup_replies(id));
    }
    replies
}

/// Cleanup replies for a ledger whose address guard still blocks server
/// deletion while the server and its root remain present.
///
/// No address reply is scripted: an unidentified unaccounted entry could be
/// any owned address, so cleanup must retain every address without probing or
/// releasing it.
fn guarded_cleanup_replies(tag: &str, id: &str) -> Vec<Reply> {
    vec![
        tagged_server_page(tag, id),
        empty_server_page(),
        server_read(id),
        Reply::new(404, String::from(r#"{"message":"not found"}"#)),
        Reply::new(200, String::from(r#"{"volumes":[]}"#)),
    ]
}

/// The replies proving one recorded address survived the server delete and
/// is released and verified absent.
fn ip_cleanup_replies(id: &str) -> Vec<Reply> {
    let present = serde_json::json!({
        "ip": {"id": id, "address": "192.0.2.10", "dynamic": true}
    })
    .to_string();
    vec![
        Reply::new(200, present),
        Reply::new(204, String::new()),
        Reply::new(404, String::from(r#"{"message":"not found"}"#)),
        Reply::new(200, String::from(r#"{"ips":[]}"#)),
    ]
}

/// Scenario: a valid address entry is followed by one whose `address` field
/// is malformed, and an address survives the create rollback's server delete.
///
/// Invariant: both identifiers reach the journal before the delete, the
/// server is rolled back, and cleanup releases the surviving owned addresses
/// by those recorded identifiers.
#[rstest]
#[tokio::test]
async fn a_mixed_address_list_records_both_ids_before_rollback_and_releases_them(
    backend_fixture: ScalewayBackend,
) -> Result<()> {
    let ledger = request_ledger();
    let response = create_reply_with_addresses(serde_json::json!([
        {"id": "ip-valid", "address": "192.0.2.10", "dynamic": true},
        {"id": "ip-malformed", "address": 17, "dynamic": true}
    ]))?;
    let mut replies = vec![
        catalogue_reply(),
        image_page(),
        empty_image_page(),
        response,
        Reply::new(204, String::new()),
    ];
    replies.extend(verified_absent());
    let (result, requests, _events) = run_create_with_ledger(
        backend_fixture.clone(),
        ledger.clone(),
        replies,
        Arc::new(RecordingSink::default()),
    )
    .await?;
    let error = result.expect_err("a malformed address entry must make the body unreadable");
    assert!(
        matches!(error, ScalewayBackendError::UnreadableCreateResponse(_)),
        "{error:?}"
    );
    assert!(
        requests.iter().any(|request| request
            .starts_with("DELETE /instance/v1/zones/fr-par-2/servers/srv-sbs-recorded ")),
        "the create rollback must delete the server: {requests:?}"
    );
    assert_recorded_owned_addresses(&ledger, &["ip-valid", "ip-malformed"]);

    let tag = ledger.tag().as_str().to_owned();
    let cleanup_script = cleanup_replies(&tag, &["ip-valid", "ip-malformed"]);
    let (cleaned, cleanup_requests) =
        cleanup_with(backend_fixture.clone(), &ledger, cleanup_script).await?;
    let report = cleaned.expect("cleanup must release the surviving addresses");
    for id in ["ip-valid", "ip-malformed"] {
        let resource = ResourceRef::public_ip(id, REQUEST_ZONE, true);
        assert!(
            report.removed.contains(&resource),
            "the surviving address {id} must be released: {report:?}"
        );
        assert!(
            cleanup_requests.iter().any(|request| request
                .starts_with(&format!("DELETE /instance/v1/zones/fr-par-2/ips/{id} "))),
            "cleanup must use the recorded identifier {id}: {cleanup_requests:?}"
        );
    }
    Ok(())
}

/// Scenario: a valid address entry is followed by one with no usable
/// identifier.
///
/// Invariant: the valid identifier is recorded, the guard is durable before
/// any await, no DELETE is sent because the unaccounted entry may name an
/// allocation, and cleanup and journal replay both keep the server undeleted.
#[rstest]
#[tokio::test]
async fn an_address_without_a_usable_identifier_keeps_the_allocation_unresolved(
    backend_fixture: ScalewayBackend,
) -> Result<()> {
    let journal = Arc::new(SnapshotSink::default());
    let ledger = ResourceLedger::with_sink(
        AllocationScope::new(REQUEST_ZONE, "proj"),
        Arc::clone(&journal) as Arc<dyn LedgerSink>,
    );
    let response = create_reply_with_addresses(serde_json::json!([
        {"id": "ip-valid", "address": "192.0.2.10", "dynamic": true},
        {"id": 17, "address": "192.0.2.11", "dynamic": true}
    ]))?;
    let replies = vec![
        catalogue_reply(),
        image_page(),
        empty_image_page(),
        response,
    ];
    let (result, requests, _events) = run_create_with_ledger(
        backend_fixture.clone(),
        ledger.clone(),
        replies,
        Arc::new(RecordingSink::default()),
    )
    .await?;
    let error = result.expect_err("an unaccounted address must keep the create unresolved");
    let ScalewayBackendError::AllocationOutcomeUnknown { detail, .. } = &error else {
        panic!("expected an unknown allocation outcome, got {error:?}");
    };
    assert!(
        detail.contains("public address") && detail.contains("srv-sbs-recorded"),
        "{detail}"
    );
    assert_recorded_owned_addresses(&ledger, &["ip-valid"]);
    assert!(
        ledger
            .find(ResourceKind::Server, "srv-sbs-recorded")
            .is_some(),
        "the server must remain recorded as the route to the unaccounted address"
    );
    assert!(ledger.has_unaccounted_public_addresses());
    assert!(ledger.has_unknown_outcome());
    assert_eq!(
        requests.len(),
        4,
        "only the catalogue, image, and create requests may run: {requests:?}"
    );
    assert!(
        !requests
            .iter()
            .any(|captured| captured.starts_with("DELETE ")),
        "an unaccounted address must prevent the server delete: {requests:?}"
    );

    let snapshot = journal
        .latest()
        .context("the journal recorded a snapshot")?;
    assert!(snapshot.public_addresses_unaccounted);
    assert_eq!(
        snapshot.unaccounted_public_addresses,
        vec![UnaccountedPublicAddress::unidentified()]
    );
    assert!(snapshot.outcome_unknown);
    assert_eq!(snapshot.pending_create, Some(PendingCreate::Server));
    assert!(
        snapshot.entries.iter().any(|entry| entry
            .resource
            .matches(ResourceKind::Server, "srv-sbs-recorded")),
        "the server and guard must share one durable snapshot"
    );

    let tag = ledger.tag().as_str().to_owned();
    let (live_cleanup, live_requests) = cleanup_with(
        backend_fixture.clone(),
        &ledger,
        guarded_cleanup_replies(&tag, "srv-sbs-recorded"),
    )
    .await?;
    assert_address_guard_blocks(live_cleanup, &live_requests, &ledger);

    let replayed =
        ResourceLedger::with_tag(snapshot.scope.clone(), snapshot.allocation.clone(), None);
    replayed.restore_snapshot(snapshot)?;
    assert!(replayed.has_unaccounted_public_addresses());
    let replay_tag = replayed.tag().as_str().to_owned();
    let (replay_cleanup, replay_requests) = cleanup_with(
        backend_fixture,
        &replayed,
        guarded_cleanup_replies(&replay_tag, "srv-sbs-recorded"),
    )
    .await?;
    assert_address_guard_blocks(replay_cleanup, &replay_requests, &replayed);
    Ok(())
}

/// Scenario: an unreadable response reports an address whose `dynamic` field
/// is malformed.
///
/// Invariant: the identifier is not classified as owned, the address guard is
/// durable, and no DELETE is sent because the allocation type could not be
/// verified.
#[rstest]
#[tokio::test]
async fn an_unreadable_unknown_address_type_is_not_owned_and_stays_unresolved(
    backend_fixture: ScalewayBackend,
) -> Result<()> {
    let ledger = request_ledger();
    let response = create_reply_with_addresses(serde_json::json!([
        {"id": "ip-unknown", "address": "192.0.2.10", "dynamic": "not-a-bool"}
    ]))?;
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
    let error = result.expect_err("an unknown address type must keep the create unresolved");
    let ScalewayBackendError::AllocationOutcomeUnknown { detail, .. } = &error else {
        panic!("expected an unknown allocation outcome, got {error:?}");
    };
    assert!(detail.contains("public address"), "{detail}");
    assert_eq!(
        ledger
            .find(ResourceKind::PublicIp, "ip-unknown")
            .map(|entry| entry.disposition),
        Some(Disposition::Borrowed),
        "an unknown allocation type must not be recorded as owned"
    );
    assert!(ledger.has_unaccounted_public_addresses());
    assert!(ledger.has_unknown_outcome());
    assert_eq!(
        ledger.unaccounted_public_addresses(),
        vec![UnaccountedPublicAddress::identified("ip-unknown")]
    );
    assert!(
        ledger
            .find(ResourceKind::Server, "srv-sbs-recorded")
            .is_some(),
        "the server must remain the route to the unverified address"
    );
    assert_eq!(
        requests.len(),
        4,
        "no rollback request may run: {requests:?}"
    );
    assert!(
        !requests
            .iter()
            .any(|captured| captured.starts_with("DELETE ")),
        "an unverified address type must prevent the server delete: {requests:?}"
    );
    Ok(())
}

/// Asserts cleanup blocked the server deletion while the address guard is set.
fn assert_address_guard_blocks(
    cleaned: Result<CleanupReport, CleanupFailure>,
    requests: &[String],
    ledger: &ResourceLedger,
) {
    let failure = cleaned.expect_err("an unaccounted address blocks server deletion");
    assert!(
        failure.residual.iter().any(|residual| {
            residual.resource.id() == "srv-sbs-recorded"
                && residual.resource.zone() == REQUEST_ZONE
                && residual
                    .cause
                    .contains("reported public address is unaccounted for")
        }),
        "the blocked server must be named with its zone: {failure:?}"
    );
    assert!(
        !requests.iter().any(|captured| {
            captured.starts_with("DELETE ") && captured.contains("/servers/srv-sbs-recorded")
        }),
        "the guarded server must not be deleted: {requests:?}"
    );
    assert!(
        !requests.iter().any(|captured| captured.contains("/ips/")),
        "no owned address may be probed or released while an entry is unidentified: {requests:?}"
    );
    assert!(ledger.has_unaccounted_public_addresses());
    assert!(ledger.has_unknown_outcome());
    assert!(
        ledger
            .find(ResourceKind::Server, "srv-sbs-recorded")
            .is_some(),
        "the server stays recorded for later recovery"
    );
}

/// Asserts each address is recorded as owned in the ledger.
fn assert_recorded_owned_addresses(ledger: &ResourceLedger, ids: &[&str]) {
    for id in ids {
        assert_eq!(
            ledger
                .find(ResourceKind::PublicIp, id)
                .map(|entry| entry.disposition),
            Some(Disposition::Owned),
            "the address {id} must be durable before rollback"
        );
    }
}
