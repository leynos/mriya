//! End-to-end create through the real `Backend::create` and a loopback API.
//!
//! The script follows the production order: catalogue, image page, empty image
//! page, then the create response. A response that cannot be decoded after the
//! provider allocated a server must still name that server, so these cases
//! assert the allocation identity, the cleanup delete and the events a
//! benchmark consumes.

use std::sync::Arc;

use anyhow::Result;
use rstest::rstest;

use super::{
    backend_fixture,
    http_stub::{Reply, request_url, server_read_with_root, with_stub},
};
use crate::{
    backend::{Backend, InstanceHandle, InstanceRequest},
    bench::lifecycle::{LifecycleEvent, RecordingSink},
    boot_volume::{BootVolumeRequest, BootVolumeType},
    ownership::{AllocationScope, ResourceKind, ResourceLedger},
    scaleway::{ScalewayBackend, ScalewayBackendError},
};

/// The zone the request uses, distinct from the fixture backend's default.
pub(super) const REQUEST_ZONE: &str = "fr-par-2";

/// A request for a 20 GB Block Storage root in [`REQUEST_ZONE`].
pub(super) fn request() -> InstanceRequest {
    InstanceRequest::builder()
        .image_label("Ubuntu 24.04 Noble Numbat")
        .instance_type("DEV1-S")
        .zone(REQUEST_ZONE)
        .project_id("proj")
        .architecture("x86_64")
        .boot_volume(BootVolumeRequest::new(BootVolumeType::Sbs, 20))
        .build()
        .expect("a complete request should build")
}

/// A ledger scoped to the request's zone and project.
///
/// The create POST and tag reconciliation must use the same scope; the shared
/// `test_ledger` fixture targets the other suites' `zone`/`proj`, which a
/// `fr-par-2` request must not silently accept.
pub(super) fn request_ledger() -> ResourceLedger {
    ResourceLedger::in_memory(AllocationScope::new(REQUEST_ZONE, "proj"))
}

/// A catalogue page returning `DEV1-S` with both storage kinds.
pub(super) fn catalogue_reply() -> Reply {
    Reply::new(
        200,
        serde_json::json!({
            "servers": {
                "DEV1-S": {
                    "volumes_constraint": {
                        "min_size": 10_000_000_000_u64,
                        "max_size": 100_000_000_000_u64,
                    },
                    "per_volume_constraint": {
                        "l_ssd": {
                            "min_size": 10_000_000_000_u64,
                            "max_size": 100_000_000_000_u64,
                        }
                    },
                    "arch": "x86_64",
                    "capabilities": {"block_storage": true},
                }
            }
        })
        .to_string(),
    )
}

/// One available image whose root can back Block Storage.
pub(super) fn image_page() -> Reply {
    Reply::new(
        200,
        serde_json::json!({
            "images": [{
                "id": "img-recorded",
                "arch": "x86_64",
                "state": "available",
                "creation_date": "2026-11-01T00:00:00Z",
                "root_volume": {
                    "size": 10_000_000_000_u64,
                    "volume_type": "sbs_snapshot",
                }
            }]
        })
        .to_string(),
    )
}

/// The end of the image list.
pub(super) fn empty_image_page() -> Reply { Reply::new(200, String::from(r#"{"images":[]}"#)) }

/// The recorded SBS-rooted create response.
pub(super) fn created_response() -> Reply {
    Reply::new(
        201,
        include_str!("fixtures/create-server-sbs-recorded.json").to_owned(),
    )
}

/// A create response truncated after a complete identifier.
pub(super) fn truncated_create_response() -> Reply {
    Reply::new(
        201,
        String::from(r#"{"server":{"id":"srv-truncated","state":"stopped","volumes":"#),
    )
}

/// The Block Storage read for the recorded root.
pub(super) fn block_volume_reply() -> Reply {
    Reply::new(
        200,
        String::from(r#"{"id":"vol-sbs-root-recorded","type":"sbs_5k","size":20000000000}"#),
    )
}

/// The power-on response.
pub(super) fn power_on_reply() -> Reply { Reply::new(202, String::from("{}")) }

/// The delete response for a cleanup outcome.
pub(super) fn delete_reply(status: u16) -> Reply {
    Reply::new(
        status,
        if status == 500 {
            String::from(r#"{"message":"boom"}"#)
        } else {
            String::new()
        },
    )
}

/// Runs `create` against the supplied reply script and returns the result with
/// the captured requests and the lifecycle sink events.
pub(super) async fn run_create(
    backend: ScalewayBackend,
    replies: Vec<Reply>,
    sink: Arc<RecordingSink>,
) -> Result<(
    Result<crate::backend::InstanceHandle, ScalewayBackendError>,
    Vec<String>,
    Vec<LifecycleEvent>,
)> {
    run_create_with_ledger(backend, request_ledger(), replies, sink).await
}

/// Runs `create` with an explicit ledger, so a case can inspect it afterwards.
pub(super) async fn run_create_with_ledger(
    backend: ScalewayBackend,
    ledger: ResourceLedger,
    replies: Vec<Reply>,
    sink: Arc<RecordingSink>,
) -> Result<(
    Result<crate::backend::InstanceHandle, ScalewayBackendError>,
    Vec<String>,
    Vec<LifecycleEvent>,
)> {
    let observed = backend.with_lifecycle_sink(sink.clone());
    let (result, requests) = with_stub(observed, replies, async |stubbed| {
        stubbed.create(&request(), &ledger).await
    })
    .await?;
    Ok((result, requests, sink.events()))
}

/// Scenario: a recorded SBS-rooted create completes.
///
/// Invariant: the handle carries the verified SBS boot allocation, the create
/// POST targeted the request zone, and the sink reports exactly one created
/// resource naming the server.
#[rstest]
#[tokio::test]
async fn create_returns_a_handle_for_the_recorded_sbs_root(
    backend_fixture: ScalewayBackend,
) -> Result<()> {
    let sink = Arc::new(RecordingSink::default());
    let replies = vec![
        catalogue_reply(),
        image_page(),
        empty_image_page(),
        created_response(),
        block_volume_reply(),
        power_on_reply(),
    ];

    let (result, requests, events) = run_create(backend_fixture, replies, sink).await?;
    let handle = result?;
    assert_recorded_handle(&handle);
    assert_verified_sbs_root(&handle);
    assert_create_request(&requests);
    assert_one_created_event(&events);
    Ok(())
}

/// Asserts the handle names the recorded server in the request zone.
fn assert_recorded_handle(handle: &InstanceHandle) {
    assert_eq!(handle.id, "srv-sbs-recorded");
    assert_eq!(handle.zone, REQUEST_ZONE);
}

/// Asserts the handle carries the verified SBS root.
fn assert_verified_sbs_root(handle: &InstanceHandle) {
    let allocation = handle
        .boot_volume
        .as_ref()
        .expect("the handle should carry the verified boot allocation");
    assert_eq!(allocation.root.id, "vol-sbs-root-recorded");
    assert_eq!(allocation.root.volume_type, BootVolumeType::Sbs);
    assert_eq!(allocation.root.size_bytes, 20_000_000_000);
}

/// Asserts the fourth request is the create POST for the request zone.
fn assert_create_request(requests: &[String]) {
    assert_eq!(requests.len(), 6);
    let create = requests.get(3).expect("create request missing");
    assert_eq!(
        request_url(create).expect("create request URL").path(),
        "/instance/v1/zones/fr-par-2/servers"
    );
}

/// Asserts the sink reported exactly the created server.
fn assert_one_created_event(events: &[LifecycleEvent]) {
    assert_eq!(
        events,
        vec![LifecycleEvent::ResourceCreated {
            provider: String::from("scaleway"),
            resource_id: String::from("srv-sbs-recorded"),
            location: String::from(REQUEST_ZONE),
            product: String::from("DEV1-S"),
        }]
    );
}

/// Scenario: a decoded success response omits its root volume.
///
/// Invariant: an omitted root is not evidence that no root exists, so the
/// server is recorded with the unproven-root marker in one snapshot, the
/// create fails with an unknown allocation outcome, and no DELETE is sent.
#[rstest]
#[tokio::test]
async fn a_decoded_response_without_a_root_marks_the_create_unproven(
    backend_fixture: ScalewayBackend,
) -> Result<()> {
    let sink = Arc::new(RecordingSink::default());
    let ledger = request_ledger();
    let replies = vec![
        catalogue_reply(),
        image_page(),
        empty_image_page(),
        Reply::new(
            201,
            String::from(concat!(
                r#"{"server":{"id":"srv-omitted-root","zone":"fr-par-2","#,
                r#""project":"proj","state":"stopped","volumes":{}}}"#
            )),
        ),
    ];

    let (result, requests, _events) =
        run_create_with_ledger(backend_fixture, ledger.clone(), replies, sink).await?;
    let error = result.expect_err("an omitted root cannot prove create-time ownership");
    assert!(
        matches!(
            error,
            ScalewayBackendError::AllocationOutcomeUnknown { ref detail, .. }
                if detail.contains("create-time root volume could not be proven")
        ),
        "{error:?}"
    );
    assert!(
        ledger
            .find(ResourceKind::Server, "srv-omitted-root")
            .is_some(),
        "the created server must remain recorded for recovery"
    );
    assert!(ledger.has_unproven_root());
    assert!(ledger.reported_root_id().is_none());
    assert_eq!(ledger.entries_of(ResourceKind::InstanceVolume), Vec::new());
    assert_eq!(ledger.entries_of(ResourceKind::BlockVolume), Vec::new());
    assert_eq!(
        requests.len(),
        4,
        "only the create exchange runs: {requests:?}"
    );
    assert!(
        !requests
            .iter()
            .any(|captured| captured.starts_with("DELETE ")),
        "an unproven root must not delete the server: {requests:?}"
    );
    Ok(())
}

/// Scenario: the response body is truncated after a complete identifier.
///
/// Invariant: the identifier is still recovered and recorded from the bytes
/// before truncation. The body carried no usable root volume, so a later
/// teardown read naming a replacement in slot zero is not create-time
/// evidence: the server is kept for recovery, the replacement is not recorded
/// as owned, and the allocation remains unresolved with no DELETE.
#[rstest]
#[tokio::test]
async fn a_truncated_response_keeps_the_server_unresolved_without_a_root(
    backend_fixture: ScalewayBackend,
) -> Result<()> {
    let sink = Arc::new(RecordingSink::default());
    let ledger = request_ledger();
    let replies = vec![
        catalogue_reply(),
        image_page(),
        empty_image_page(),
        truncated_create_response(),
        server_read_with_root("srv-truncated", REQUEST_ZONE, "vol-replacement-root"),
    ];

    let (result, requests, events) =
        run_create_with_ledger(backend_fixture, ledger.clone(), replies, sink).await?;
    let error = result.expect_err("a truncated body must fail the create");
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
    assert!(teardown.starts_with("GET "), "{teardown}");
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
