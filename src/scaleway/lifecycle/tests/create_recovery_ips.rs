//! Production-path recovery of public-address lists in unreadable creates.
//!
//! These cases drive the real `Backend::create` and `Backend::cleanup` entry
//! points for a create response whose public-address list mixes valid and
//! malformed entries. Valid identifiers must reach the journal before a
//! rollback delete so cleanup can release an address that survives server
//! deletion; an entry with no usable identifier must keep the allocation
//! unresolved instead of deleting its only route.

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
    create_flow_recovery::{empty_server_page, tagged_server_page, verified_absent},
    http_stub::Reply,
};
use crate::{
    bench::lifecycle::RecordingSink,
    ownership::{Disposition, ResourceKind, ResourceRef},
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

/// Scenario: a valid address entry is followed by one whose `dynamic` field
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
        {"id": "ip-malformed", "address": "192.0.2.11", "dynamic": "not-a-bool"}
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
/// Invariant: the valid identifier is recorded, no DELETE is sent because the
/// unaccounted entry may name an allocation, and the outcome stays unknown so
/// the server remains available to recovery.
#[rstest]
#[tokio::test]
async fn an_address_without_a_usable_identifier_keeps_the_allocation_unresolved(
    backend_fixture: ScalewayBackend,
) -> Result<()> {
    let ledger = request_ledger();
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
        backend_fixture,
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
    assert!(
        ledger.has_unknown_outcome(),
        "the allocation outcome must remain unknown"
    );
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
    Ok(())
}

/// Asserts each address is recorded as owned in the ledger.
fn assert_recorded_owned_addresses(ledger: &crate::ownership::ResourceLedger, ids: &[&str]) {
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
