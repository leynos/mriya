//! How a failed create settles the ownership journal.
//!
//! Only a refusal the provider actually made may clear the in-flight marker.
//! A 5xx that names the commercial type, an unreadable success, and a failed
//! reconciliation all keep the tag recoverable; a scope mismatch is refused
//! before any provider request.

use std::sync::Arc;

use anyhow::Result;
use rstest::rstest;

use super::{
    backend_fixture,
    create_flow::{
        catalogue_reply,
        empty_image_page,
        image_page,
        request,
        request_ledger,
        run_create_with_ledger,
    },
    create_flow_recovery::{
        empty_server_page,
        server_error_naming_type,
        server_read,
        tagged_server_page,
    },
    http_stub::{Reply, with_stub},
    instances::local_plan,
};
use crate::{
    backend::Backend,
    bench::lifecycle::RecordingSink,
    ownership::{AllocationScope, PendingCreate, ResourceLedger},
    scaleway::{ScalewayBackend, ScalewayBackendError},
};

/// Scenario: a 5xx create body names the commercial type.
///
/// Invariant: only a 4xx proves the provider allocated nothing, so the create
/// is reconciled by its allocation tag and the recovered server is returned.
#[rstest]
#[tokio::test]
async fn a_server_error_naming_the_type_is_reconciled_by_tag(
    backend_fixture: ScalewayBackend,
) -> Result<()> {
    let ledger = request_ledger();
    let tag = ledger.tag().as_str().to_owned();
    let replies = vec![
        server_error_naming_type(),
        tagged_server_page(&tag, "srv-reconciled"),
        empty_server_page(),
        server_read("srv-reconciled"),
    ];

    let (result, requests) = with_stub(backend_fixture, replies, async |backend| {
        backend
            .create_instance_stopped(
                &request(),
                &super::resolved_boot("img-test", &local_plan()),
                &ledger,
            )
            .await
    })
    .await?;

    let server = result.expect("a 5xx naming the type must reconcile rather than refuse");
    assert_eq!(server.id, "srv-reconciled");
    assert_eq!(
        requests.len(),
        4,
        "create, tag listing, and re-read run in order"
    );
    Ok(())
}

/// Scenario: the follow-up read after a tag match names a different server or
/// another scope.
///
/// Invariant: the allocation stays unknown and pending, because recording the
/// re-read server as owned would claim an allocation the listing did not match.
#[rstest]
#[case::different_id(r#"{"server":{"id":"srv-other","state":"stopped"}}"#)]
#[case::other_zone(r#"{"server":{"id":"srv-listed","zone":"elsewhere","state":"stopped"}}"#)]
#[case::other_project(r#"{"server":{"id":"srv-listed","project":"other","state":"stopped"}}"#)]
#[tokio::test]
async fn a_reconciled_reread_must_match_the_listing_and_scope(
    backend_fixture: ScalewayBackend,
    #[case] reread: &str,
) -> Result<()> {
    let sink = Arc::new(RecordingSink::default());
    let ledger = request_ledger();
    let tag = ledger.tag().as_str().to_owned();
    let replies = vec![
        catalogue_reply(),
        image_page(),
        empty_image_page(),
        Reply::new(502, String::from(r#"{"message":"bad gateway"}"#)),
        tagged_server_page(&tag, "srv-listed"),
        empty_server_page(),
        Reply::new(200, String::from(reread)),
    ];

    let (result, requests, _events) =
        run_create_with_ledger(backend_fixture, ledger.clone(), replies, sink).await?;
    let error = result.expect_err("a mismatched re-read must stay unknown");

    assert!(
        matches!(
            error,
            ScalewayBackendError::AllocationOutcomeUnknown { ref detail, .. }
                if detail.contains("did not match")
        ),
        "{error:?}"
    );
    assert_eq!(ledger.pending_create(), Some(PendingCreate::Server));
    assert!(
        ledger.has_unknown_outcome(),
        "a mismatched re-read must keep the allocation unknown"
    );
    assert!(
        !requests
            .iter()
            .any(|request| request.starts_with("DELETE ")),
        "no rollback may follow an unresolved reconciliation: {requests:?}"
    );
    Ok(())
}

/// Scenario: an accepted POST whose body names no server, and a tag lookup
/// that is denied.
///
/// Invariant: the outcome is unknown rather than an ordinary provider error,
/// the pending marker is kept, and the unknown flag makes recovery keep the
/// journal.
#[rstest]
#[tokio::test]
async fn an_unreadable_create_with_a_failed_lookup_stays_unknown(
    backend_fixture: ScalewayBackend,
) -> Result<()> {
    let sink = Arc::new(RecordingSink::default());
    let ledger = request_ledger();
    let replies = vec![
        catalogue_reply(),
        image_page(),
        empty_image_page(),
        Reply::new(201, String::from("not-json")),
        Reply::new(403, String::from(r#"{"message":"denied","type":"denied"}"#)),
    ];

    let (result, requests, _events) =
        run_create_with_ledger(backend_fixture, ledger.clone(), replies, sink).await?;
    let error = result.expect_err("an unreadable body without an id cannot succeed");
    assert!(
        matches!(error, ScalewayBackendError::AllocationOutcomeUnknown { .. }),
        "{error:?}"
    );
    assert_eq!(
        requests.len(),
        5,
        "the failed tag listing is the last request"
    );
    assert_eq!(ledger.pending_create(), Some(PendingCreate::Server));
    assert!(ledger.has_unknown_outcome());
    Ok(())
}

/// Scenario: the provider rejects the create with a 4xx.
///
/// Invariant: a refusal proves nothing was allocated, so the pending marker is
/// settled and the journal is not kept as unknown.
#[rstest]
#[tokio::test]
async fn a_client_rejection_settles_the_pending_marker(
    backend_fixture: ScalewayBackend,
) -> Result<()> {
    let sink = Arc::new(RecordingSink::default());
    let ledger = request_ledger();
    let replies = vec![
        catalogue_reply(),
        image_page(),
        empty_image_page(),
        Reply::new(
            400,
            String::from(r#"{"message":"no such image","type":"denied"}"#),
        ),
    ];

    let (result, requests, _events) =
        run_create_with_ledger(backend_fixture, ledger.clone(), replies, sink).await?;
    let error = result.expect_err("a rejected create must fail");
    assert!(
        matches!(error, ScalewayBackendError::Rejected { .. }),
        "{error:?}"
    );
    assert_eq!(requests.len(), 4, "no reconciliation follows a refusal");
    assert_eq!(ledger.pending_create(), None);
    assert!(!ledger.has_unknown_outcome());
    Ok(())
}

/// Scenario: the request zone and project differ from the ledger's scope.
///
/// Invariant: the create is refused before any provider request, because the
/// POST and the tag reconciliation would otherwise address different
/// coordinates.
#[rstest]
#[tokio::test]
async fn a_request_ledger_scope_mismatch_is_refused_before_any_request(
    backend_fixture: ScalewayBackend,
) -> Result<()> {
    let ledger = ResourceLedger::in_memory(AllocationScope::new("elsewhere", "other"));

    let (result, requests) = with_stub(backend_fixture, Vec::new(), async |backend| {
        backend.create(&request(), &ledger).await
    })
    .await?;

    let error = result.expect_err("a mismatched scope must be refused");
    assert!(
        matches!(
            error,
            ScalewayBackendError::Validation(ref message)
                if message.contains("elsewhere") && message.contains("zone")
        ),
        "{error:?}"
    );
    assert!(
        requests.is_empty(),
        "no provider request may precede the scope check: {requests:?}"
    );
    Ok(())
}
