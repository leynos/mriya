//! Lifecycle-event and resource-safety cases for create and volume operations.
//!
//! The retained classification policy treats a readable non-2xx create body as
//! `Rejected`, or as `InstanceTypeUnavailable` when the structured body
//! identifies the requested type, with no uncertain-allocation event. That
//! policy does not prove the provider refused the request, so a malformed or
//! truncated 2xx create body, or an unreadable non-2xx error body, must still
//! preserve the recovered identity or emit uncertainty so a benchmark can sweep
//! leftovers.

use std::sync::Arc;

use anyhow::Result;
use rstest::rstest;

use super::{
    backend_fixture,
    base_request,
    create_flow::run_create,
    http_stub::{Reply, with_stub},
    instances::local_plan,
};
use crate::{
    bench::lifecycle::RecordingSink,
    scaleway::{ScalewayBackend, ScalewayBackendError},
    volume::VolumeRequest,
};

/// A truncated error body advertising more bytes than the stub sends.
fn truncated_error(status: u16) -> Reply {
    Reply::new(status, String::from(r#"{"message":"partial"}"#)).interrupted(16)
}

/// Runs a create with `reply` and returns its error.
async fn create_error(backend: ScalewayBackend, reply: Reply) -> Result<ScalewayBackendError> {
    let (result, _) = with_stub(backend, vec![reply], async |stubbed| {
        stubbed
            .create_instance_stopped(&base_request(), "img-test", &local_plan())
            .await
            .map(drop)
    })
    .await?;
    Ok(result.expect_err("a rejection must fail the create"))
}

/// Scenario: a readable create 5xx is classified as a rejection, not an
/// uncertain allocation.
///
/// Invariant: the create wrapper reports `Rejected` and the lifecycle sink
/// emits no `AllocationUncertain` event. A readable 5xx does not prove the
/// provider left no server behind; this is the retained policy recorded in ADR
/// 0003.
#[rstest]
#[tokio::test]
async fn a_readable_create_5xx_emits_no_uncertain_event(
    backend_fixture: ScalewayBackend,
) -> Result<()> {
    let sink = Arc::new(RecordingSink::default());
    let backend = backend_fixture.with_lifecycle_sink(sink.clone());
    let error = create_error(backend, Reply::new(503, "upstream unavailable")).await?;
    assert_eq!(
        error,
        ScalewayBackendError::Rejected {
            message: String::from("status 503: upstream unavailable"),
        }
    );
    assert!(
        sink.events().is_empty(),
        "a readable rejection must not emit an uncertain allocation: {:?}",
        sink.events()
    );
    Ok(())
}

/// Scenario: a readable create rejection on the full workflow still reports no
/// uncertainty event.
///
/// Invariant: the workflow stops after the create POST and never emits a
/// resource-created or uncertain-allocation event, including for a readable
/// 5xx response.
#[rstest]
#[case::client_error(400, r#"{"type":"denied","message":"bad image"}"#, "status 400: ")]
#[case::server_error(503, "upstream unavailable", "status 503: upstream unavailable")]
#[tokio::test]
async fn a_readable_create_rejection_does_not_emit_a_lifecycle_event(
    backend_fixture: ScalewayBackend,
    #[case] status: u16,
    #[case] body: &'static str,
    #[case] expected_message: &'static str,
) -> Result<()> {
    let sink = Arc::new(RecordingSink::default());
    let replies = vec![
        super::create_flow::catalogue_reply(),
        super::create_flow::image_page(),
        super::create_flow::empty_image_page(),
        Reply::new(status, body),
    ];
    let (result, _, events) = run_create(backend_fixture, replies, sink).await?;
    assert!(
        matches!(
            result,
            Err(ScalewayBackendError::Rejected { ref message }) if message.starts_with(expected_message)
        ),
        "expected Rejected with {expected_message:?}, got {result:?}"
    );
    assert!(
        events.is_empty(),
        "no event may follow a rejection: {events:?}"
    );
    Ok(())
}

/// Scenario: a malformed 2xx create body that still names its server.
///
/// Invariant: the recovery DELETE targets the named server and the allocation
/// is reported uncertain with the recovered identifier.
#[rstest]
#[tokio::test]
async fn a_malformed_create_body_recovers_the_server_id(
    backend_fixture: ScalewayBackend,
) -> Result<()> {
    let sink = Arc::new(RecordingSink::default());
    let replies = vec![
        super::create_flow::catalogue_reply(),
        super::create_flow::image_page(),
        super::create_flow::empty_image_page(),
        Reply::new(201, r#"{"server":{"id":"srv-recovered","state":42}}"#),
        Reply::new(204, String::new()),
    ];
    let (result, requests, events) = run_create(backend_fixture, replies, sink).await?;
    let ScalewayBackendError::UnreadableCreateResponse(details) = result.expect_err("must fail")
    else {
        panic!("expected UnreadableCreateResponse");
    };
    assert_eq!(details.server_id, "srv-recovered");
    let delete = requests.last().expect("cleanup delete missing");
    assert!(delete.starts_with("DELETE "), "{delete}");
    assert!(
        delete.contains("/zones/fr-par-2/servers/srv-recovered"),
        "{delete}"
    );
    let [crate::bench::lifecycle::LifecycleEvent::AllocationUncertain { resource_id, .. }] =
        events.as_slice()
    else {
        panic!("expected one uncertain allocation: {events:?}");
    };
    assert_eq!(resource_id.as_deref(), Some("srv-recovered"));
    Ok(())
}

/// Scenario: an interrupted 2xx create body with no identifier.
///
/// Invariant: no DELETE is sent, because there is no server identifier to
/// address, and the allocation is reported uncertain without an identifier.
#[rstest]
#[tokio::test]
async fn an_interrupted_create_body_without_id_sends_no_delete(
    backend_fixture: ScalewayBackend,
) -> Result<()> {
    let sink = Arc::new(RecordingSink::default());
    let replies = vec![
        super::create_flow::catalogue_reply(),
        super::create_flow::image_page(),
        super::create_flow::empty_image_page(),
        Reply::new(201, r#"{"server":{"id":"srv-"#).interrupted(16),
    ];
    let (result, requests, events) = run_create(backend_fixture, replies, sink).await?;
    assert!(
        result
            .expect_err("must fail")
            .to_string()
            .contains("not cleaned up")
    );
    assert_eq!(requests.len(), 4, "no DELETE may follow an unknown id");
    let [crate::bench::lifecycle::LifecycleEvent::AllocationUncertain { resource_id, .. }] =
        events.as_slice()
    else {
        panic!("expected one uncertain allocation: {events:?}");
    };
    assert_eq!(*resource_id, None);
    Ok(())
}

/// Scenario: a volume-create transport failure has no response to classify.
///
/// Invariant: the error is `Provider` and the lifecycle sink emits no event,
/// because the request never reached a provider that could allocate a volume.
#[rstest]
#[tokio::test]
async fn a_volume_create_transport_failure_emits_no_event(
    mut backend_fixture: ScalewayBackend,
) -> Result<()> {
    let sink = Arc::new(RecordingSink::default());
    let stub = super::http_stub::StubApi::start(vec![]).await?;
    let base_url = stub.base_url.clone();
    stub.shutdown().await;
    backend_fixture.instance_api_base = base_url;
    let error = backend_fixture
        .with_lifecycle_sink(sink.clone())
        .create_volume(&VolumeRequest::new("cache", 10_000_000_000, "zone", "proj"))
        .await
        .expect_err("a connection failure must fail");
    assert!(
        matches!(&error, ScalewayBackendError::Provider { message } if message.starts_with("Request:")),
        "{error:?}"
    );
    assert!(
        sink.events().is_empty(),
        "unexpected events: {:?}",
        sink.events()
    );
    Ok(())
}

/// Scenario: a volume-create response whose body cannot be read.
///
/// Invariant: both a truncated 2xx body and a truncated error body emit
/// `AllocationUncertain(None)`, because the provider may have created a volume
/// whose identifier was never learned.
#[rstest]
#[case::truncated_success(Reply::new(201, r#"{"volume":{"id":"vol-1","zone":"zone"}}"#).interrupted(16))]
#[case::truncated_error(truncated_error(500))]
#[tokio::test]
async fn a_volume_create_unreadable_body_emits_uncertainty(
    backend_fixture: ScalewayBackend,
    #[case] reply: Reply,
) -> Result<()> {
    let sink = Arc::new(RecordingSink::default());
    let backend = backend_fixture.with_lifecycle_sink(sink.clone());
    let (result, _) = with_stub(backend, vec![reply], async |stubbed| {
        stubbed
            .create_volume(&VolumeRequest::new("cache", 10_000_000_000, "zone", "proj"))
            .await
            .map(drop)
    })
    .await?;
    let error = result.expect_err("an unreadable response must fail");
    assert!(
        matches!(error, ScalewayBackendError::Provider { .. }),
        "{error:?}"
    );
    let events = sink.events();
    assert!(
        matches!(
            events.as_slice(),
            [
                crate::bench::lifecycle::LifecycleEvent::AllocationUncertain {
                    resource_id: None,
                    ..
                }
            ]
        ),
        "expected one uncertain allocation, got {events:?}"
    );
    Ok(())
}

/// Scenario: a readable volume-create rejection.
///
/// Invariant: it maps to `VolumeCreateFailed` and emits no uncertainty event,
/// because the provider refused the create.
#[rstest]
#[tokio::test]
async fn a_readable_volume_create_rejection_emits_no_event(
    backend_fixture: ScalewayBackend,
) -> Result<()> {
    let sink = Arc::new(RecordingSink::default());
    let backend = backend_fixture.with_lifecycle_sink(sink.clone());
    let (result, _) = with_stub(
        backend,
        vec![Reply::new(404, r#"{"message":"no such project"}"#)],
        async |stubbed| {
            stubbed
                .create_volume(&VolumeRequest::new("cache", 10_000_000_000, "zone", "proj"))
                .await
                .map(drop)
        },
    )
    .await?;
    assert_eq!(
        result.expect_err("a rejection must fail"),
        ScalewayBackendError::VolumeCreateFailed {
            name: String::from("cache"),
            zone: String::from("zone"),
            message: String::from(r#"status 404: {"message":"no such project"}"#),
        }
    );
    assert!(
        sink.events().is_empty(),
        "unexpected events: {:?}",
        sink.events()
    );
    Ok(())
}
