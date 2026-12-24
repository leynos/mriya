//! Unproven create-time roots carried through cleanup and recovery.
//!
//! A create response that cannot be decoded but still names its server records
//! that server and, when it reported no usable root volume, marks the root
//! unproven in the ledger. These production-path cases drive the real
//! `Backend::create` and `Backend::cleanup` entry points for both refreshed
//! attachment maps — an empty map and a replacement volume in slot zero — and
//! replay the durable journal through recovery cleanup. None may delete the
//! server while its create-time root remains unproven.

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
        truncated_create_response,
    },
    create_flow_recovery::{empty_server_page, tagged_server_page},
    create_root_cancel::SnapshotSink,
    http_stub::{Reply, server_read_with_root},
};
use crate::{
    bench::lifecycle::RecordingSink,
    ownership::{AllocationScope, LedgerSink, ResourceKind, ResourceLedger},
    scaleway::{ScalewayBackend, ScalewayBackendError},
};

/// A teardown read reporting the recovered server with an empty volume map.
fn empty_refreshed_map() -> Reply {
    Reply::new(
        200,
        serde_json::json!({
            "server": {
                "id": "srv-truncated",
                "zone": REQUEST_ZONE,
                "project": "proj",
                "state": "stopped",
                "volumes": {}
            }
        })
        .to_string(),
    )
}

/// The refreshed-map replies and the detail each must produce in the create
/// error.
#[rstest]
#[case::empty_refreshed_map(empty_refreshed_map(), "the refreshed attachment map is empty")]
#[case::replaced_root(
    server_read_with_root("srv-truncated", REQUEST_ZONE, "vol-replacement-root"),
    "the refreshed attachment map cannot prove the create-time root"
)]
#[tokio::test]
async fn an_unproven_root_blocks_immediate_cleanup_for_both_refreshed_maps(
    backend_fixture: ScalewayBackend,
    #[case] refreshed: Reply,
    #[case] expected_detail: &str,
) -> Result<()> {
    let ledger = request_ledger();
    let replies = vec![
        catalogue_reply(),
        image_page(),
        empty_image_page(),
        truncated_create_response(),
        refreshed,
    ];
    let (result, _create_requests, _events) = run_create_with_ledger(
        backend_fixture.clone(),
        ledger.clone(),
        replies,
        Arc::new(RecordingSink::default()),
    )
    .await?;
    assert_unproven_create(result, &ledger, expected_detail);

    let tag = ledger.tag().as_str().to_owned();
    let cleanup_replies = vec![
        tagged_server_page(&tag, "srv-truncated"),
        empty_server_page(),
    ];
    let (cleaned, cleanup_requests) =
        cleanup_with(backend_fixture, &ledger, cleanup_replies).await?;
    assert_cleanup_blocked(cleaned, &cleanup_requests, &ledger);
    Ok(())
}

/// Asserts the create failed as an unproven root with the server retained.
fn assert_unproven_create(
    result: Result<crate::backend::InstanceHandle, ScalewayBackendError>,
    ledger: &ResourceLedger,
    expected_detail: &str,
) {
    let error = result.expect_err("a truncated body must fail the create");
    let ScalewayBackendError::AllocationOutcomeUnknown { detail, .. } = &error else {
        panic!("expected an unknown allocation outcome, got {error:?}");
    };
    assert!(detail.contains(expected_detail), "{detail}");
    assert!(
        ledger.has_unproven_root(),
        "the create failure must record the unproven root"
    );
    assert!(ledger.reported_root_id().is_none());
    assert!(ledger.has_unknown_outcome());
    assert!(ledger.find(ResourceKind::Server, "srv-truncated").is_some());
    assert!(
        ledger
            .find(ResourceKind::InstanceVolume, "vol-replacement-root")
            .is_none(),
        "a refreshed map must never be recorded as the create-time root"
    );
}

/// Asserts cleanup failed on the unproven root without deleting the server.
fn assert_cleanup_blocked(
    cleaned: Result<crate::cleanup::CleanupReport, crate::cleanup::CleanupFailure>,
    requests: &[String],
    ledger: &ResourceLedger,
) {
    let failure = cleaned.expect_err("an unproven root blocks server deletion");
    assert!(
        failure
            .causes
            .iter()
            .any(|cause| cause.contains("create-time root volume could not be proven")),
        "{failure:?}"
    );
    assert!(
        !failure
            .causes
            .iter()
            .any(|cause| cause.contains("server create outcome unresolved")),
        "tag reconciliation must settle the pending marker: {failure:?}"
    );
    assert!(
        !requests
            .iter()
            .any(|captured| captured.starts_with("DELETE ")),
        "an unproven root must not delete the server: {requests:?}"
    );
    assert_eq!(
        requests.len(),
        2,
        "only the tag reconciliation listing runs: {requests:?}"
    );
    assert!(ledger.find(ResourceKind::Server, "srv-truncated").is_some());
    assert!(ledger.has_unknown_outcome());
    assert!(ledger.has_unproven_root());
    assert!(ledger.reported_root_id().is_none());
}

/// Scenario: the create fails with an unproven root and the durable journal is
/// replayed by recovery.
///
/// Invariant: the restored ledger carries the unproven-root marker, tag
/// reconciliation settles the pending create marker, and cleanup fails without
/// deleting the server.
#[rstest]
#[tokio::test]
async fn a_replayed_unproven_root_journal_blocks_recovery_cleanup(
    backend_fixture: ScalewayBackend,
) -> Result<()> {
    let journal = Arc::new(SnapshotSink::default());
    let scope = AllocationScope::new(REQUEST_ZONE, "proj");
    let ledger = ResourceLedger::with_sink(scope, Arc::clone(&journal) as Arc<dyn LedgerSink>);
    let replies = vec![
        catalogue_reply(),
        image_page(),
        empty_image_page(),
        truncated_create_response(),
        server_read_with_root("srv-truncated", REQUEST_ZONE, "vol-replacement-root"),
    ];
    let (result, _create_requests, _events) = run_create_with_ledger(
        backend_fixture.clone(),
        ledger,
        replies,
        Arc::new(RecordingSink::default()),
    )
    .await?;
    let error = result.expect_err("a truncated body must fail the create");
    assert!(
        matches!(error, ScalewayBackendError::AllocationOutcomeUnknown { .. }),
        "{error:?}"
    );

    let snapshot = journal
        .latest()
        .context("the journal recorded a snapshot")?;
    assert!(snapshot.root_unproven, "the journal must record the marker");
    assert!(snapshot.outcome_unknown);
    assert!(snapshot.reported_root_id.is_none());
    let replayed =
        ResourceLedger::with_tag(snapshot.scope.clone(), snapshot.allocation.clone(), None);
    replayed.restore_snapshot(snapshot)?;
    assert!(replayed.has_unproven_root());

    let tag = replayed.tag().as_str().to_owned();
    let cleanup_replies = vec![
        tagged_server_page(&tag, "srv-truncated"),
        empty_server_page(),
    ];
    let (cleaned, cleanup_requests) =
        cleanup_with(backend_fixture, &replayed, cleanup_replies).await?;
    assert_cleanup_blocked(cleaned, &cleanup_requests, &replayed);
    Ok(())
}
