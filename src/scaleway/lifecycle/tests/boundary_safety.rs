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
    create_flow_recovery::empty_server_page,
    http_stub::{Reply, with_stub},
    instances::local_plan,
    one_listing_reconcile_window,
    resolved_boot,
    test_ledger,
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

/// Runs a create against a short reconciliation window and returns its error.
async fn create_short(
    mut backend: ScalewayBackend,
    replies: Vec<Reply>,
) -> Result<ScalewayBackendError> {
    backend.poll_interval = std::time::Duration::from_millis(100);
    backend.wait_timeout = std::time::Duration::from_millis(50);
    let (result, _) = with_stub(backend, replies, async |stubbed| {
        stubbed
            .create_instance_stopped(
                &base_request(),
                &resolved_boot("img-test", &local_plan()),
                &test_ledger(),
            )
            .await
            .map(drop)
    })
    .await?;
    Ok(result.expect_err("a failed create must report its error"))
}

/// A malformed 2xx create body naming its server and root, so the cleanup can
/// record the root and DELETE the server without a provider root read.
fn malformed_with_root(id: &str) -> Reply {
    Reply::new(
        201,
        serde_json::json!({
            "server": {
                "id": id,
                "state": 42,
                "volumes": {
                    "0": {
                        "id": "vol-recovered-root",
                        "volume_type": "l_ssd",
                        "boot": true,
                    }
                }
            }
        })
        .to_string(),
    )
}

/// Scenario: a readable create 5xx is ambiguous, not a definite rejection.
///
/// Invariant: the create wrapper reconciles by allocation tag, reports an
/// unknown outcome when the listing finds nothing, and emits an
/// `AllocationUncertain` event. A readable 5xx does not prove the provider
/// left no server behind.
#[rstest]
#[tokio::test]
async fn a_readable_create_5xx_emits_an_uncertain_event(
    backend_fixture: ScalewayBackend,
) -> Result<()> {
    let sink = Arc::new(RecordingSink::default());
    let backend = backend_fixture.with_lifecycle_sink(sink.clone());
    let error = create_short(
        backend,
        vec![Reply::new(503, "upstream unavailable"), empty_server_page()],
    )
    .await?;
    assert!(
        matches!(error, ScalewayBackendError::AllocationOutcomeUnknown { .. }),
        "{error:?}"
    );
    assert_eq!(
        sink.events().len(),
        1,
        "an ambiguous create must emit one uncertain allocation: {:?}",
        sink.events()
    );
    Ok(())
}

/// Scenario: a readable create rejection on the full workflow reports no
/// resource-created or uncertainty event for a definite 4xx refusal, while a
/// 5xx is reconciled and emits one uncertainty event.
#[rstest]
#[case::client_error(400, r#"{"type":"denied","message":"bad image"}"#, false)]
#[case::server_error(503, "upstream unavailable", true)]
#[tokio::test]
async fn a_readable_create_rejection_does_not_emit_a_lifecycle_event(
    mut backend_fixture: ScalewayBackend,
    #[case] status: u16,
    #[case] body: &'static str,
    #[case] expects_reconcile: bool,
) -> Result<()> {
    let expected_message = format!("status {status}: ");
    if expects_reconcile {
        backend_fixture.poll_interval = std::time::Duration::from_millis(100);
        backend_fixture.wait_timeout = std::time::Duration::from_millis(50);
    }
    let sink = Arc::new(RecordingSink::default());
    let mut replies = vec![
        super::create_flow::catalogue_reply(),
        super::create_flow::image_page(),
        super::create_flow::empty_image_page(),
        Reply::new(status, body),
    ];
    if expects_reconcile {
        replies.push(empty_server_page());
    }
    let (result, _, events) = run_create(backend_fixture, replies, sink).await?;
    if expects_reconcile {
        assert!(
            matches!(
                result,
                Err(ScalewayBackendError::AllocationOutcomeUnknown { .. })
            ),
            "expected reconciliation for {status}, got {result:?}"
        );
        assert!(
            matches!(
                events.as_slice(),
                [crate::bench::lifecycle::LifecycleEvent::AllocationUncertain { .. }]
            ),
            "a 5xx must emit one uncertain allocation: {events:?}"
        );
        return Ok(());
    }
    assert!(
        matches!(
            result,
            Err(ScalewayBackendError::Rejected { ref message }) if message.starts_with(&expected_message)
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
/// Invariant: the server is recorded with its create-time root, the recovery
/// DELETE targets the named server, the absence is verified, and the
/// allocation is reported uncertain with the recovered identifier.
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
        malformed_with_root("srv-recovered"),
        Reply::new(204, String::new()),
        Reply::new(404, String::from(r#"{"message":"not found"}"#)),
        empty_server_page(),
    ];
    let (result, requests, events) = run_create(backend_fixture, replies, sink).await?;
    let ScalewayBackendError::UnreadableCreateResponse(details) = result.expect_err("must fail")
    else {
        panic!("expected UnreadableCreateResponse");
    };
    assert_eq!(details.server_id, "srv-recovered");
    let delete = requests.get(4).expect("cleanup delete missing");
    assert!(delete.starts_with("DELETE "), "{delete}");
    assert!(
        delete.contains("/zones/fr-par-2/servers/srv-recovered"),
        "{delete}"
    );
    assert_eq!(requests.len(), 7, "{requests:?}");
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
/// address; the create reconciles by tag, reports an unknown outcome when the
/// listing finds nothing, and emits an uncertain allocation without an id.
#[rstest]
#[tokio::test]
async fn an_interrupted_create_body_without_id_sends_no_delete(
    mut backend_fixture: ScalewayBackend,
) -> Result<()> {
    one_listing_reconcile_window(&mut backend_fixture);
    let sink = Arc::new(RecordingSink::default());
    let replies = vec![
        super::create_flow::catalogue_reply(),
        super::create_flow::image_page(),
        super::create_flow::empty_image_page(),
        Reply::new(201, r#"{"server":{"id":"srv-"#).interrupted(16),
        empty_server_page(),
    ];
    let (result, requests, events) = run_create(backend_fixture, replies, sink).await?;
    assert!(
        matches!(
            result.expect_err("must fail"),
            ScalewayBackendError::AllocationOutcomeUnknown { .. }
        ),
        "an unresolved create must report an unknown outcome"
    );
    assert_eq!(requests.len(), 5, "no DELETE may follow an unknown id");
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
        .create_volume(
            &VolumeRequest::new("cache", 10_000_000_000, "zone", "proj"),
            &test_ledger(),
        )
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
/// Invariant: both a truncated 2xx body and a truncated 4xx body fail without
/// creating a handle; a truncated 2xx is reconciled by tag and emits
/// `AllocationUncertain(None)`, while a truncated 4xx is the provider's
/// definite refusal and emits no event.
#[rstest]
#[case::truncated_success(Reply::new(201, r#"{"volume":{"id":"vol-1","zone":"zone"}}"#).interrupted(16), true)]
#[case::truncated_client_error(truncated_error(400), false)]
#[tokio::test]
async fn a_volume_create_unreadable_body_emits_uncertainty(
    mut backend_fixture: ScalewayBackend,
    #[case] reply: Reply,
    #[case] expects_reconcile: bool,
) -> Result<()> {
    if expects_reconcile {
        backend_fixture.poll_interval = std::time::Duration::from_millis(100);
        backend_fixture.wait_timeout = std::time::Duration::from_millis(50);
    }
    let sink = Arc::new(RecordingSink::default());
    let backend = backend_fixture.with_lifecycle_sink(sink.clone());
    let mut replies = vec![reply];
    if expects_reconcile {
        replies.push(Reply::new(200, String::from(r#"{"volumes":[]}"#)));
        replies.push(Reply::new(200, String::from(r#"{"volumes":[]}"#)));
    }
    let ledger = test_ledger();
    let (result, _) = with_stub(backend, replies, async |stubbed| {
        stubbed
            .create_volume(
                &VolumeRequest::new("cache", 10_000_000_000, "zone", "proj"),
                &ledger,
            )
            .await
            .map(drop)
    })
    .await?;
    let error = result.expect_err("an unreadable response must fail");
    if expects_reconcile {
        assert!(
            matches!(error, ScalewayBackendError::AllocationOutcomeUnknown { .. }),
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
    } else {
        assert!(
            matches!(error, ScalewayBackendError::VolumeCreateFailed { .. }),
            "{error:?}"
        );
        assert!(
            sink.events().is_empty(),
            "unexpected events: {:?}",
            sink.events()
        );
    }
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
                .create_volume(
                    &VolumeRequest::new("cache", 10_000_000_000, "zone", "proj"),
                    &test_ledger(),
                )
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
