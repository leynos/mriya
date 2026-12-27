//! Create-to-cleanup and replay protection for duplicate address metadata.
//!
//! A create response can report one address identifier in both its list and
//! legacy single field, with a missing or contradicting allocation type. The
//! create must record that address as borrowed with the durable address guard,
//! and cleanup and journal replay must keep both the server and the address
//! protected instead of releasing an address whose ownership was not proven.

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
    create_flow_recovery::{empty_server_page, server_read, tagged_server_page},
    create_root_cancel::SnapshotSink,
    http_stub::Reply,
};
use crate::{
    bench::lifecycle::RecordingSink,
    cleanup::{CleanupFailure, CleanupReport},
    ownership::{
        AllocationScope,
        CreateGuards,
        Disposition,
        LedgerSink,
        LedgerSnapshot,
        PendingCreate,
        ResourceKind,
        ResourceLedger,
        ResourceRef,
        UnaccountedPublicAddress,
    },
    scaleway::{ScalewayBackend, ScalewayBackendError},
};

/// The recorded create body reporting `single` in the legacy field and `list`
/// in the address list.
fn create_reply_with_duplicate(
    single: serde_json::Value,
    list: serde_json::Value,
) -> Result<Reply> {
    let mut body: serde_json::Value =
        serde_json::from_str(include_str!("fixtures/create-server-sbs-recorded.json"))
            .context("the recorded create fixture should be JSON")?;
    let server = body
        .pointer_mut("/server")
        .and_then(serde_json::Value::as_object_mut)
        .context("the recorded fixture should carry a server object")?;
    server.insert(String::from("public_ip"), single);
    server.insert(String::from("public_ips"), list);
    Ok(Reply::new(
        201,
        serde_json::to_string(&body).context("the recovered body should encode")?,
    ))
}

/// Cleanup replies for a guarded create whose root was never recorded: tag
/// reconciliation, an absent root family, a volume scan, and the blocked
/// server's power-off read.
fn guarded_duplicate_cleanup_replies(tag: &str) -> Vec<Reply> {
    vec![
        tagged_server_page(tag, "srv-sbs-recorded"),
        empty_server_page(),
        Reply::new(404, String::from(r#"{"message":"not found"}"#)),
        Reply::new(200, String::from(r#"{"volumes":[]}"#)),
        Reply::new(200, String::from(r#"{"volumes":[]}"#)),
        Reply::new(404, String::from(r#"{"message":"not found"}"#)),
        Reply::new(200, String::from(r#"{"volumes":[]}"#)),
        server_read("srv-sbs-recorded"),
    ]
}

/// Runs the create with `single`/`list`, asserts the guarded duplicate state,
/// and returns the latest durable snapshot and the live ledger.
async fn guarded_duplicate_create(
    backend: ScalewayBackend,
    single: serde_json::Value,
    list: serde_json::Value,
) -> Result<(LedgerSnapshot, ResourceLedger)> {
    let journal = Arc::new(SnapshotSink::default());
    let ledger = ResourceLedger::with_sink(
        AllocationScope::new(REQUEST_ZONE, "proj"),
        Arc::clone(&journal) as Arc<dyn LedgerSink>,
    );
    let replies = vec![
        catalogue_reply(),
        image_page(),
        empty_image_page(),
        create_reply_with_duplicate(single, list)?,
    ];
    let (result, requests, _events) = run_create_with_ledger(
        backend,
        ledger.clone(),
        replies,
        Arc::new(RecordingSink::default()),
    )
    .await?;
    let error = result.expect_err("unproven duplicate metadata must fail the create");
    assert!(
        matches!(error, ScalewayBackendError::AllocationOutcomeUnknown { .. }),
        "{error:?}"
    );
    assert_eq!(
        requests.len(),
        4,
        "no rollback request may run: {requests:?}"
    );
    assert_duplicate_guard(&ledger);
    let snapshot = journal
        .latest()
        .context("the journal recorded the guarded snapshot")?;
    assert!(snapshot.public_addresses_unaccounted);
    assert_eq!(
        snapshot.unaccounted_public_addresses,
        vec![UnaccountedPublicAddress::identified("ip-dup")]
    );
    assert_eq!(snapshot.pending_create, Some(PendingCreate::Server));
    Ok((snapshot, ledger))
}

/// Asserts `ip-dup` is borrowed, listed once as unaccounted, and guarded.
fn assert_duplicate_guard(ledger: &ResourceLedger) {
    assert_eq!(
        ledger
            .find(ResourceKind::PublicIp, "ip-dup")
            .map(|entry| entry.disposition),
        Some(Disposition::Borrowed),
        "a duplicate address whose type is not proven must stay borrowed"
    );
    assert_eq!(
        ledger.unaccounted_public_addresses(),
        vec![UnaccountedPublicAddress::identified("ip-dup")]
    );
    assert!(ledger.has_unaccounted_public_addresses());
    assert!(ledger.has_unknown_outcome());
}

/// Asserts cleanup retained both the server and the unproven address without
/// probing or deleting the address.
fn assert_duplicate_retained(cleaned: &Result<CleanupReport, CleanupFailure>, requests: &[String]) {
    let failure = cleaned
        .as_ref()
        .expect_err("the guarded duplicate address blocks cleanup");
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
        !requests
            .iter()
            .any(|request| request.contains("/ips/ip-dup")),
        "an unproven duplicate address must not be probed or released: {requests:?}"
    );
}

/// Scenario: a decoded create reports one identifier with missing or
/// contradicting types in both field orders.
///
/// Invariant: the create records the address as borrowed with the guard, and
/// cleanup retains the server and leaves the address untouched.
#[rstest]
#[case::list_dynamic_legacy_untyped(
    serde_json::json!({"id": "ip-dup", "address": "192.0.2.10"}),
    serde_json::json!([{"id": "ip-dup", "address": "192.0.2.10", "dynamic": true}])
)]
#[case::list_untyped_legacy_dynamic(
    serde_json::json!({"id": "ip-dup", "address": "192.0.2.10", "dynamic": true}),
    serde_json::json!([{"id": "ip-dup", "address": "192.0.2.10"}])
)]
#[case::list_dynamic_legacy_static(
    serde_json::json!({"id": "ip-dup", "address": "192.0.2.10", "dynamic": false}),
    serde_json::json!([{"id": "ip-dup", "address": "192.0.2.10", "dynamic": true}])
)]
#[case::list_static_legacy_dynamic(
    serde_json::json!({"id": "ip-dup", "address": "192.0.2.10", "dynamic": true}),
    serde_json::json!([{"id": "ip-dup", "address": "192.0.2.10", "dynamic": false}])
)]
#[tokio::test]
async fn a_duplicate_with_unproven_type_blocks_create_and_cleanup(
    backend_fixture: ScalewayBackend,
    #[case] single: serde_json::Value,
    #[case] list: serde_json::Value,
) -> Result<()> {
    let (_snapshot, ledger) =
        guarded_duplicate_create(backend_fixture.clone(), single, list).await?;
    let tag = ledger.tag().as_str().to_owned();

    let (cleaned, requests) = cleanup_with(
        backend_fixture,
        &ledger,
        guarded_duplicate_cleanup_replies(&tag),
    )
    .await?;

    assert_duplicate_retained(&cleaned, &requests);
    assert_duplicate_guard(&ledger);
    Ok(())
}

/// Scenario: the guarded create journal is replayed through cleanup.
///
/// Invariant: replay preserves the borrowed disposition and the guard, and
/// cleanup again retains the server without touching the address.
#[rstest]
#[case::list_dynamic_legacy_untyped(
    serde_json::json!({"id": "ip-dup", "address": "192.0.2.10"}),
    serde_json::json!([{"id": "ip-dup", "address": "192.0.2.10", "dynamic": true}])
)]
#[case::list_untyped_legacy_dynamic(
    serde_json::json!({"id": "ip-dup", "address": "192.0.2.10", "dynamic": true}),
    serde_json::json!([{"id": "ip-dup", "address": "192.0.2.10"}])
)]
#[case::list_dynamic_legacy_static(
    serde_json::json!({"id": "ip-dup", "address": "192.0.2.10", "dynamic": false}),
    serde_json::json!([{"id": "ip-dup", "address": "192.0.2.10", "dynamic": true}])
)]
#[case::list_static_legacy_dynamic(
    serde_json::json!({"id": "ip-dup", "address": "192.0.2.10", "dynamic": true}),
    serde_json::json!([{"id": "ip-dup", "address": "192.0.2.10", "dynamic": false}])
)]
#[tokio::test]
async fn a_replayed_duplicate_journal_keeps_the_address_protected(
    backend_fixture: ScalewayBackend,
    #[case] single: serde_json::Value,
    #[case] list: serde_json::Value,
) -> Result<()> {
    let (snapshot, _live) = guarded_duplicate_create(backend_fixture.clone(), single, list).await?;
    let replayed =
        ResourceLedger::with_tag(snapshot.scope.clone(), snapshot.allocation.clone(), None);
    replayed.restore_snapshot(snapshot)?;
    assert_duplicate_guard(&replayed);
    let tag = replayed.tag().as_str().to_owned();

    let (cleaned, requests) = cleanup_with(
        backend_fixture,
        &replayed,
        guarded_duplicate_cleanup_replies(&tag),
    )
    .await?;

    assert_duplicate_retained(&cleaned, &requests);
    assert_duplicate_guard(&replayed);
    Ok(())
}

/// Scenario: an earlier journal recorded the address as owned and also listed
/// it as unaccounted.
///
/// Invariant: cleanup does not release an address whose ownership is recorded
/// alongside an unaccounted entry for the same identifier.
#[rstest]
#[tokio::test]
async fn an_owned_address_also_listed_unaccounted_is_not_released(
    backend_fixture: ScalewayBackend,
) -> Result<()> {
    let ledger = ResourceLedger::in_memory(AllocationScope::new(REQUEST_ZONE, "proj"));
    ledger
        .record_creation_with_guards_durable(
            vec![
                (
                    ResourceRef::server("srv-sbs-recorded", REQUEST_ZONE),
                    Disposition::Owned,
                ),
                (
                    ResourceRef::public_ip("ip-dup", REQUEST_ZONE, true),
                    Disposition::Owned,
                ),
            ],
            None,
            CreateGuards {
                unaccounted_public_addresses: vec![UnaccountedPublicAddress::identified("ip-dup")],
                ..CreateGuards::default()
            },
        )
        .expect("the in-memory ledger records the guarded creation");

    let (cleaned, requests) = cleanup_with(
        backend_fixture,
        &ledger,
        vec![server_read("srv-sbs-recorded")],
    )
    .await?;

    assert_duplicate_retained(&cleaned, &requests);
    let failure = cleaned.expect_err("the address remains protected");
    assert!(
        failure.residual.iter().any(|residual| {
            residual.resource.id() == "ip-dup"
                && residual.cause.contains("listed as unaccounted for")
        }),
        "the protected address must be named as residual: {failure:?}"
    );
    assert!(
        ledger.has_unaccounted_public_addresses(),
        "the guard must stay set for the unresolved address"
    );
    Ok(())
}
