//! Create-response recovery cases for an interrupted or ambiguous response.
//!
//! These share the create-flow script but cover the body-read and identity
//! failures that a whole-body parse would mishandle. A body that still names
//! its server is recorded and rolled back; one that names nothing is
//! reconciled by allocation tag, and a failed lookup stays unknown.

use std::sync::Arc;

use anyhow::Result;
use rstest::rstest;

use super::{
    backend_fixture,
    create_flow::{
        REQUEST_ZONE,
        catalogue_reply,
        empty_image_page,
        image_page,
        request,
        request_ledger,
        run_create,
        run_create_with_ledger,
        truncated_create_response,
    },
    http_stub::{Reply, request_url, server_read_with_root, with_stub},
    instances::local_plan,
    one_listing_reconcile_window,
    resolved_boot,
};
use crate::{
    bench::lifecycle::{LifecycleEvent, RecordingSink},
    ownership::{PendingCreate, ResourceKind},
    scaleway::{ScalewayBackend, ScalewayBackendError},
};

/// The recorded response made undecodable by a non-string `state`.
pub(super) fn unreadable_create_response() -> Reply {
    let mut body: serde_json::Value =
        serde_json::from_str(include_str!("fixtures/create-server-sbs-recorded.json"))
            .expect("the recorded create fixture should be JSON");
    *body
        .pointer_mut("/server/state")
        .expect("the recorded server should carry a state") = serde_json::json!(42);
    Reply::new(
        201,
        serde_json::to_string(&body).expect("the unreadable variation should encode"),
    )
}

/// Replies that confirm a server is gone after its delete was accepted.
pub(super) fn verified_absent() -> Vec<Reply> {
    vec![
        Reply::new(404, String::from(r#"{"message":"not found"}"#)),
        empty_server_page(),
    ]
}

/// An empty server listing, which ends pagination and confirms absence.
pub(super) fn empty_server_page() -> Reply { Reply::new(200, String::from(r#"{"servers":[]}"#)) }

/// A listing page carrying one server tagged with `tag` in the request zone.
pub(super) fn tagged_server_page(tag: &str, id: &str) -> Reply {
    Reply::new(
        200,
        serde_json::json!({
            "servers": [{
                "id": id,
                "zone": REQUEST_ZONE,
                "project": "proj",
                "state": "stopped",
                "tags": [tag],
            }]
        })
        .to_string(),
    )
}

/// A single-server read reply.
pub(super) fn server_read(id: &str) -> Reply {
    Reply::new(
        200,
        serde_json::json!({
            "server": {"id": id, "state": "stopped"}
        })
        .to_string(),
    )
}

/// A 5xx create rejection whose body names the commercial type.
///
/// Only a 4xx is a refusal, so this body must still be reconciled by tag even
/// though it names the requested type.
pub(super) fn server_error_naming_type() -> Reply {
    Reply::new(
        500,
        String::from(
            r#"{"message":"type unavailable","type":"invalid_arguments","resource":"commercial_type"}"#,
        ),
    )
}

/// Scenario: the HTTP body read fails after the identifier arrived.
///
/// Invariant: the bytes received before the failure still name the server, so
/// it is recorded durably from those bytes. The truncated body carried no
/// usable root volume, so a later teardown read is not create-time evidence:
/// the server stays recorded and the allocation remains unresolved with no
/// DELETE. A whole-body read would discard those bytes and lose the only
/// record of a billing server.
#[rstest]
#[tokio::test]
async fn an_interrupted_body_keeps_the_named_server_unresolved(
    backend_fixture: ScalewayBackend,
) -> Result<()> {
    let sink = Arc::new(RecordingSink::default());
    let ledger = request_ledger();
    let replies = vec![
        catalogue_reply(),
        image_page(),
        empty_image_page(),
        truncated_create_response().interrupted(16),
        server_read_with_root("srv-truncated", REQUEST_ZONE, "vol-replacement-root"),
    ];

    let (result, requests, events) =
        run_create_with_ledger(backend_fixture, ledger.clone(), replies, sink).await?;
    let error = result.expect_err("an interrupted body must fail the create");
    let ScalewayBackendError::AllocationOutcomeUnknown { detail, .. } = &error else {
        panic!("expected an unknown allocation outcome, got {error:?}");
    };
    assert!(detail.contains("srv-truncated"), "{detail}");
    assert!(
        ledger.find(ResourceKind::Server, "srv-truncated").is_some(),
        "the recovered server must remain recorded for recovery"
    );
    assert!(
        ledger
            .find(ResourceKind::InstanceVolume, "vol-replacement-root")
            .is_none(),
        "the refreshed root must not be recorded as the created root"
    );
    assert!(ledger.reported_root_id().is_none());

    assert_eq!(
        requests.len(),
        5,
        "only the teardown read follows the create"
    );
    let teardown = requests.get(4).expect("teardown read missing");
    assert_eq!(
        request_url(teardown)?.path(),
        "/instance/v1/zones/fr-par-2/servers/srv-truncated"
    );
    assert!(
        !requests
            .iter()
            .any(|captured| captured.starts_with("DELETE ")),
        "an unproven root must not delete the server: {requests:?}"
    );

    let [LifecycleEvent::AllocationUncertain { resource_id, .. }] = events.as_slice() else {
        panic!("expected one uncertain allocation, got {events:?}");
    };
    assert_eq!(resource_id.as_deref(), Some("srv-truncated"));
    Ok(())
}

/// Scenario: a 502 body read fails after a server identifier arrived.
///
/// Invariant: only a success status proves the provider applied the create, so
/// the bytes are not treated as a rollback target. The create is reconciled by
/// its allocation tag like a complete 5xx, and no DELETE is sent.
#[rstest]
#[tokio::test]
async fn an_interrupted_error_body_is_reconciled_by_tag(
    backend_fixture: ScalewayBackend,
) -> Result<()> {
    let ledger = request_ledger();
    let tag = ledger.tag().as_str().to_owned();
    let replies = vec![
        Reply::new(
            502,
            r#"{"server":{"id":"srv-interrupted","state":"stopped"}}"#,
        )
        .interrupted(16),
        tagged_server_page(&tag, "srv-reconciled"),
        empty_server_page(),
        server_read("srv-reconciled"),
    ];

    let (result, requests) = with_stub(backend_fixture, replies, async |backend| {
        backend
            .create_instance_stopped(
                &request(),
                &resolved_boot("img-test", &local_plan()),
                &ledger,
            )
            .await
    })
    .await?;

    let server = result.expect("an interrupted 502 must reconcile by tag");
    assert_eq!(server.id, "srv-reconciled");
    assert!(
        !requests
            .iter()
            .any(|request| request.starts_with("DELETE ")),
        "no rollback may target an id from an error body: {requests:?}"
    );
    Ok(())
}

/// Scenario: the HTTP body read fails before any identifier arrived.
///
/// Invariant: nothing is named, so the create is reconciled by its allocation
/// tag; a listing that cannot settle it leaves the outcome unknown, keeps the
/// pending marker, and aims no DELETE at a guessed target.
#[rstest]
#[tokio::test]
async fn an_interrupted_body_without_an_id_stays_unknown(
    mut backend_fixture: ScalewayBackend,
) -> Result<()> {
    one_listing_reconcile_window(&mut backend_fixture);
    let sink = Arc::new(RecordingSink::default());
    let ledger = request_ledger();
    let replies = vec![
        catalogue_reply(),
        image_page(),
        empty_image_page(),
        Reply::new(201, r#"{"server":{"id":"srv-"#).interrupted(16),
        empty_server_page(),
    ];

    let (result, requests, events) =
        run_create_with_ledger(backend_fixture, ledger.clone(), replies, sink).await?;
    let error = result.expect_err("an interrupted body must fail the create");
    assert!(
        matches!(error, ScalewayBackendError::AllocationOutcomeUnknown { .. }),
        "{error:?}"
    );
    assert_eq!(requests.len(), 5, "no DELETE may follow an unknown id");
    assert_eq!(ledger.pending_create(), Some(PendingCreate::Server));
    assert!(ledger.has_unknown_outcome());
    let [LifecycleEvent::AllocationUncertain { resource_id, .. }] = events.as_slice() else {
        panic!("expected one uncertain allocation, got {events:?}");
    };
    assert_eq!(resource_id.as_deref(), None);
    Ok(())
}

/// A create response whose decoded identifier is blank.
fn blank_id_create_response() -> Reply {
    Reply::new(
        201,
        String::from(r#"{"server":{"id":"   ","state":"stopped"}}"#),
    )
}

/// Scenario: the create response decodes but its identifier is blank.
///
/// Invariant: no handle is built and no DELETE is sent, because no identifier
/// can address the server. The tag is the only correlation, so the create is
/// reconciled and a failed lookup leaves the outcome unknown.
#[rstest]
#[tokio::test]
async fn a_blank_create_id_is_reconciled_by_tag(
    mut backend_fixture: ScalewayBackend,
) -> Result<()> {
    one_listing_reconcile_window(&mut backend_fixture);
    let sink = Arc::new(RecordingSink::default());
    let replies = vec![
        catalogue_reply(),
        image_page(),
        empty_image_page(),
        blank_id_create_response(),
        empty_server_page(),
    ];

    let (result, requests, events) = run_create(backend_fixture, replies, sink).await?;
    let error = result.expect_err("a blank identifier cannot produce a handle");
    assert!(
        matches!(error, ScalewayBackendError::AllocationOutcomeUnknown { .. }),
        "{error:?}"
    );
    assert_eq!(requests.len(), 5, "no DELETE may follow a blank id");

    let [LifecycleEvent::AllocationUncertain { resource_id, .. }] = events.as_slice() else {
        panic!("expected one uncertain allocation, got {events:?}");
    };
    assert_eq!(*resource_id, None);
    Ok(())
}

/// Scenario: a response names two different servers.
///
/// Invariant: the identity is ambiguous, so no DELETE is aimed at either one;
/// the tag is reconciled instead and a failed lookup stays unknown.
#[rstest]
#[tokio::test]
async fn a_duplicate_create_id_sends_no_delete(mut backend_fixture: ScalewayBackend) -> Result<()> {
    one_listing_reconcile_window(&mut backend_fixture);
    let sink = Arc::new(RecordingSink::default());
    let replies = vec![
        catalogue_reply(),
        image_page(),
        empty_image_page(),
        Reply::new(
            201,
            r#"{"server":{"id":"srv-a","id":"srv-b","state":"stopped"}}"#,
        ),
        empty_server_page(),
    ];

    let (result, requests, events) = run_create(backend_fixture, replies, sink).await?;
    let error = result.expect_err("a duplicate id must fail the create");
    assert!(
        matches!(error, ScalewayBackendError::AllocationOutcomeUnknown { .. }),
        "{error:?}"
    );
    assert_eq!(requests.len(), 5, "no DELETE may target an ambiguous id");
    let [LifecycleEvent::AllocationUncertain { resource_id, .. }] = events.as_slice() else {
        panic!("expected one uncertain allocation, got {events:?}");
    };
    assert_eq!(resource_id.as_deref(), None);
    Ok(())
}

/// Scenario: a response repeats `server.id` with a null second value.
///
/// Invariant: the conflicting fields do not establish a trustworthy identity,
/// so no DELETE is aimed at the earlier string.
#[rstest]
#[tokio::test]
async fn a_conflicting_create_id_sends_no_delete(
    mut backend_fixture: ScalewayBackend,
) -> Result<()> {
    one_listing_reconcile_window(&mut backend_fixture);
    let sink = Arc::new(RecordingSink::default());
    let replies = vec![
        catalogue_reply(),
        image_page(),
        empty_image_page(),
        Reply::new(
            201,
            r#"{"server":{"id":"srv-a","id":null,"state":"stopped"}}"#,
        ),
        empty_server_page(),
    ];

    let (result, requests, events) = run_create(backend_fixture, replies, sink).await?;
    let error = result.expect_err("a conflicting id must fail the create");
    assert!(
        matches!(error, ScalewayBackendError::AllocationOutcomeUnknown { .. }),
        "{error:?}"
    );
    assert_eq!(requests.len(), 5, "no DELETE may target an ambiguous id");
    let [LifecycleEvent::AllocationUncertain { resource_id, .. }] = events.as_slice() else {
        panic!("expected one uncertain allocation, got {events:?}");
    };
    assert_eq!(resource_id.as_deref(), None);
    Ok(())
}

/// Scenario: an unreadable response carries a padded identifier.
///
/// Invariant: the value is not trimmed into a DELETE target, because the
/// provider did not name that trimmed server; reconciliation by tag is the
/// only safe route.
#[rstest]
#[tokio::test]
async fn a_padded_create_id_sends_no_delete(mut backend_fixture: ScalewayBackend) -> Result<()> {
    one_listing_reconcile_window(&mut backend_fixture);
    let sink = Arc::new(RecordingSink::default());
    let replies = vec![
        catalogue_reply(),
        image_page(),
        empty_image_page(),
        Reply::new(201, r#"{"server":{"id":" srv-a ","state":42}}"#),
        empty_server_page(),
    ];

    let (result, requests, events) = run_create(backend_fixture, replies, sink).await?;
    let error = result.expect_err("a padded identifier must fail the create");
    assert!(
        matches!(error, ScalewayBackendError::AllocationOutcomeUnknown { .. }),
        "{error:?}"
    );
    assert_eq!(requests.len(), 5, "no DELETE may target a trimmed id");
    let [LifecycleEvent::AllocationUncertain { resource_id, .. }] = events.as_slice() else {
        panic!("expected one uncertain allocation, got {events:?}");
    };
    assert_eq!(resource_id.as_deref(), None);
    Ok(())
}
