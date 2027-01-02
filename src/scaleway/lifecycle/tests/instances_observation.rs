//! Lifecycle-observation tests for the create and teardown boundaries.
//!
//! The benchmark seam reports the identifiers a run actually allocated and
//! tore down. These cases drive the observation wrapper through the loopback
//! stub, so a record cannot silently lose a resource.

use anyhow::Result;
use rstest::rstest;

use super::{
    backend_fixture,
    base_request,
    http_stub::{Reply, with_stub},
    instances::created_instance,
    one_listing_reconcile_window,
};
use crate::{
    backend::InstanceRequest,
    boot_volume::{BootVolumePlan, BootVolumeType, CompatibilityDefault},
    scaleway::{ScalewayBackend, ScalewayBackendError},
};

/// A create response whose body is not a server, so the call reports a
/// provider error after the provider has already allocated the resource.
fn created_but_unreadable() -> Reply {
    Reply::new(
        201,
        String::from(r#"{"servers":"not what the schema says"}"#),
    )
}

/// Scenario: a successful creation reports the resource it created.
///
/// Invariant: the lifecycle sink receives one `ResourceCreated` event whose
/// identifier and location are the ones the provider returned, so a benchmark
/// record can name the resource instead of guessing an identifier.
#[rstest]
#[tokio::test]
async fn a_successful_creation_reports_the_resource_it_created(
    backend_fixture: ScalewayBackend,
    base_request: InstanceRequest,
) -> Result<()> {
    use crate::bench::lifecycle::{LifecycleEvent, RecordingSink};

    let sink = std::sync::Arc::new(RecordingSink::default());
    let backend = backend_fixture.with_lifecycle_sink(sink.clone());
    let plan = BootVolumePlan::new(
        BootVolumeType::Local,
        20_000_000_000,
        CompatibilityDefault::default(),
    );
    let (result, _) = with_stub(backend, vec![created_instance()], async |stubbed| {
        stubbed
            .create_instance_stopped_observed(
                &base_request,
                &super::resolved_boot("img-test", &plan),
                &super::test_ledger(),
            )
            .await
    })
    .await?;
    result?;

    assert_eq!(
        sink.events(),
        vec![LifecycleEvent::ResourceCreated {
            provider: String::from("scaleway"),
            resource_id: String::from("id"),
            location: String::from("zone"),
            product: String::from("type"),
        }]
    );
    Ok(())
}

/// Scenario: a create call whose response cannot be read.
///
/// Invariant: the sink receives an `AllocationUncertain` event rather than a
/// `ResourceCreated` event, because the provider may have allocated a resource
/// whose identifier the client never learned. That is the difference between a
/// campaign that can sweep its leftovers and one that cannot.
#[rstest]
#[tokio::test]
async fn an_unreadable_create_response_reports_an_uncertain_allocation(
    mut backend_fixture: ScalewayBackend,
    base_request: InstanceRequest,
) -> Result<()> {
    use crate::bench::lifecycle::{LifecycleEvent, RecordingSink};

    one_listing_reconcile_window(&mut backend_fixture);
    let sink = std::sync::Arc::new(RecordingSink::default());
    let backend = backend_fixture.with_lifecycle_sink(sink.clone());
    let plan = BootVolumePlan::new(
        BootVolumeType::Local,
        20_000_000_000,
        CompatibilityDefault::default(),
    );
    let replies = vec![
        created_but_unreadable(),
        super::create_flow_recovery::empty_server_page(),
    ];
    let (result, _) = with_stub(backend, replies, async |stubbed| {
        stubbed
            .create_instance_stopped_observed(
                &base_request,
                &super::resolved_boot("img-test", &plan),
                &super::test_ledger(),
            )
            .await
    })
    .await?;
    let error = result.expect_err("an unreadable body is an unknown outcome");
    assert!(
        matches!(error, ScalewayBackendError::AllocationOutcomeUnknown { .. }),
        "{error:?}"
    );

    let events = sink.events();
    assert!(
        matches!(
            events.as_slice(),
            [LifecycleEvent::AllocationUncertain { provider, location, .. }]
                if provider == "scaleway" && location == "zone"
        ),
        "expected one uncertain allocation, got {events:?}"
    );
    Ok(())
}

/// Scenario: a teardown that the provider confirms.
///
/// Invariant: the sink sees the delete request and then a verified teardown, in
/// that order, so a campaign can distinguish "we asked" from "the provider
/// confirmed nothing remains".
#[rstest]
#[tokio::test]
async fn a_verified_teardown_reports_both_events(backend_fixture: ScalewayBackend) -> Result<()> {
    use crate::{
        Backend,
        backend::InstanceHandle,
        bench::lifecycle::{LifecycleEvent, RecordingSink},
    };

    let sink = std::sync::Arc::new(RecordingSink::default());
    let mut backend = backend_fixture.with_lifecycle_sink(sink.clone());
    // The delete response, then two empty listings that end pagination.
    let delete = Reply::new(204, String::new());
    let empty_page = Reply::new(200, String::from(r#"{"servers":[]}"#));
    let stub = super::http_stub::StubApi::start(vec![delete, empty_page]).await?;
    backend.instance_api_base.clone_from(&stub.base_url);

    backend
        .destroy(InstanceHandle {
            id: String::from("srv-1"),
            zone: String::from("zone"),
            boot_volume: None,
            provisioned: None,
        })
        .await?;
    stub.finish().await?;

    assert_eq!(
        sink.events(),
        vec![
            LifecycleEvent::TeardownRequested {
                provider: String::from("scaleway"),
                resource_id: String::from("srv-1"),
            },
            LifecycleEvent::TeardownVerified {
                provider: String::from("scaleway"),
                resource_id: String::from("srv-1"),
            },
        ]
    );
    Ok(())
}

/// A 2xx create response whose body cannot be decoded but still names its
/// server and create-time root.
fn unreadable_with_id() -> Reply {
    Reply::new(
        201,
        String::from(
            r#"{"server":{"id":"srv-9","state":42,"volumes":{"0":{"id":"vol-srv-9-root","volume_type":"l_ssd","boot":true}}}}"#,
        ),
    )
}

/// A successful delete reply.
fn deleted() -> Reply { Reply::new(204, String::new()) }

/// A rejected delete reply.
fn delete_rejected() -> Reply { Reply::new(500, String::from(r#"{"message":"boom"}"#)) }

/// Runs the create wrapper against the supplied delete reply and returns the
/// error and the sink events.
async fn recoverable_create(
    backend_fixture: ScalewayBackend,
    delete: Reply,
    verification: Vec<Reply>,
    base_request: InstanceRequest,
) -> Result<(
    ScalewayBackendError,
    Vec<crate::bench::lifecycle::LifecycleEvent>,
)> {
    use crate::bench::lifecycle::RecordingSink;

    let sink = std::sync::Arc::new(RecordingSink::default());
    let backend = backend_fixture.with_lifecycle_sink(sink.clone());
    let plan = BootVolumePlan::new(
        BootVolumeType::Local,
        20_000_000_000,
        CompatibilityDefault::default(),
    );
    let mut replies = vec![unreadable_with_id(), delete];
    replies.extend(verification);

    let (result, _) = with_stub(backend, replies, async |stubbed| {
        stubbed
            .create_instance_stopped_observed(
                &base_request,
                &super::resolved_boot("img-test", &plan),
                &super::test_ledger(),
            )
            .await
    })
    .await?;
    let error = result.expect_err("an unreadable body must fail the create");
    Ok((error, sink.events()))
}

/// Whether the best-effort delete after an unreadable create succeeds.
#[derive(Clone, Copy, Debug)]
enum CleanupOutcome {
    /// The provider accepted the delete.
    Deleted,
    /// The provider rejected the delete.
    Rejected,
}

/// Scenario: an unreadable create response that still names its server,
/// whichever way the cleanup delete goes.
///
/// Invariant: the recovered identifier reaches the lifecycle sink structurally
/// as an uncertain allocation, so a benchmark residual record can name it even
/// when the create fails. A delete verified as absent reports the structured
/// unreadable-response error; one whose verification fails stays unknown.
#[rstest]
#[case::successful_delete(CleanupOutcome::Deleted)]
#[case::failed_delete(CleanupOutcome::Rejected)]
#[tokio::test]
async fn a_recoverable_unreadable_create_reports_its_id(
    backend_fixture: ScalewayBackend,
    base_request: InstanceRequest,
    #[case] outcome: CleanupOutcome,
) -> Result<()> {
    let (delete, verification) = match outcome {
        CleanupOutcome::Deleted => (deleted(), super::create_flow_recovery::verified_absent()),
        CleanupOutcome::Rejected => (delete_rejected(), Vec::new()),
    };
    let (error, events) =
        recoverable_create(backend_fixture, delete, verification, base_request).await?;
    match outcome {
        CleanupOutcome::Deleted => {
            let ScalewayBackendError::UnreadableCreateResponse(details) = &error else {
                panic!("expected an unreadable-response failure, got {error:?}");
            };
            assert_eq!(details.server_id, "srv-9");
            assert_eq!(details.zone, "zone");
            assert!(
                details.teardown_failure.is_none(),
                "{:?}",
                details.teardown_failure
            );
        }
        CleanupOutcome::Rejected => assert!(
            matches!(error, ScalewayBackendError::AllocationOutcomeUnknown { .. }),
            "{error:?}"
        ),
    }
    let [event] = events.as_slice() else {
        panic!("expected one event, got {events:?}");
    };
    let crate::bench::lifecycle::LifecycleEvent::AllocationUncertain {
        provider,
        location,
        reason,
        resource_id,
    } = event
    else {
        panic!("expected an uncertain allocation, got {event:?}");
    };
    assert_eq!(provider, "scaleway");
    assert_eq!(location, "zone");
    assert!(reason.contains("srv-9"), "{reason}");
    assert_eq!(resource_id.as_deref(), Some("srv-9"));
    Ok(())
}
