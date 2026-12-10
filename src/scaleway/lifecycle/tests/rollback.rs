//! Loopback tests for cleanup after a partial server creation.
//!
//! A failed post-POST step must remove the server, and a failure that leaves
//! the cache's attachment uncertain retains it so the provider cannot delete
//! the cache with the server.

use anyhow::Result;
use rstest::rstest;

use super::{
    backend_fixture,
    base_request,
    http_stub::{request_url, with_stub},
    provision::{
        CACHE_ID,
        action_rejected,
        at,
        attach_rejected,
        attached_instance,
        attached_server,
        available_volume,
        created_server,
        deleted,
        detach_rejected,
        detached_server,
        in_use_volume,
        request_with_volume,
    },
};
use crate::{
    backend::{Backend, InstanceRequest},
    boot_volume::{BootVolumePlan, BootVolumeType, CompatibilityDefault},
    scaleway::{ScalewayBackend, ScalewayBackendError},
};

/// A local root matching the create fixture.
fn local_plan() -> BootVolumePlan {
    BootVolumePlan::new(
        BootVolumeType::Local,
        10_000_000_000,
        CompatibilityDefault::default(),
    )
}

/// Scenario: the provider rejects the attachment after the server exists.
///
/// Invariant: cleanup destroys the server and returns the original attach
/// error, leaving nothing billing. A 4xx proves nothing was attached, so no
/// detach is attempted.
#[rstest]
#[tokio::test]
async fn a_rejected_attachment_destroys_the_server(
    backend_fixture: ScalewayBackend,
    base_request: InstanceRequest,
) -> Result<()> {
    let request = request_with_volume(&base_request);
    let plan = local_plan();
    let (result, requests) = with_stub(
        backend_fixture,
        vec![
            available_volume(),
            created_server(),
            attach_rejected(),
            deleted(),
        ],
        async |backend| {
            backend
                .create_with_plan_and_image(&request, "img-test", &plan)
                .await
        },
    )
    .await?;

    assert_eq!(
        result.expect_err("a rejected attach must fail"),
        ScalewayBackendError::VolumeAttachmentFailed {
            volume_id: String::from(CACHE_ID),
            instance_id: String::from("id"),
            status: 400,
            message: attach_rejected().body,
        }
    );
    assert_eq!(requests.len(), 4, "{requests:?}");
    assert!(at(&requests, 3).starts_with("DELETE /instance/v1/zones/zone/servers/id "));
    Ok(())
}

/// Scenario: power-on fails after the cache was attached.
///
/// Invariant: the cache is detached and proven `available` before the server
/// is deleted, so deleting the server cannot delete the cache.
#[rstest]
#[tokio::test]
async fn a_power_on_failure_detaches_before_destroying(
    backend_fixture: ScalewayBackend,
    base_request: InstanceRequest,
) -> Result<()> {
    let request = request_with_volume(&base_request);
    let plan = local_plan();
    let (result, requests) = with_stub(
        backend_fixture,
        vec![
            available_volume(),
            created_server(),
            attached_server(),
            in_use_volume(),
            action_rejected(),
            attached_instance(),
            detached_server(),
            available_volume(),
            deleted(),
        ],
        async |backend| {
            backend
                .create_with_plan_and_image(&request, "img-test", &plan)
                .await
        },
    )
    .await?;

    let error = result.expect_err("a rejected power-on must fail");
    assert!(
        matches!(error, ScalewayBackendError::Provider { ref message } if message.contains("poweron rejected")),
        "{error:?}"
    );
    assert_eq!(requests.len(), 9, "{requests:?}");
    assert_eq!(
        request_url(at(&requests, 6))?.path(),
        "/instance/v1/zones/zone/servers/id/detach-volume"
    );
    assert!(at(&requests, 8).starts_with("DELETE /instance/v1/zones/zone/servers/id "));
    Ok(())
}

/// Scenario: the cleanup cannot detach the cache.
///
/// Invariant: the server is retained and the returned error reports both the
/// original failure and the cleanup failure, so the cache cannot be deleted
/// with the server.
#[rstest]
#[tokio::test]
async fn a_failed_detachment_retains_the_server(
    backend_fixture: ScalewayBackend,
    base_request: InstanceRequest,
) -> Result<()> {
    let request = request_with_volume(&base_request);
    let plan = local_plan();
    let (result, requests) = with_stub(
        backend_fixture,
        vec![
            available_volume(),
            created_server(),
            attached_server(),
            in_use_volume(),
            action_rejected(),
            attached_instance(),
            detach_rejected(),
        ],
        async |backend| {
            backend
                .create_with_plan_and_image(&request, "img-test", &plan)
                .await
        },
    )
    .await?;

    let error = result.expect_err("a failed rollback must fail");
    let ScalewayBackendError::CreateCleanupFailed { message, .. } = &error else {
        return Err(anyhow::anyhow!(
            "expected CreateCleanupFailed, got {error:?}"
        ));
    };
    assert!(message.contains("left running"), "{message}");
    // The real backend error must reach the trait decision that stops init
    // from deleting a volume it cannot prove is detached.
    assert!(
        ScalewayBackend::cache_may_be_attached(&error),
        "a retained server must report the cache as possibly attached"
    );
    assert_eq!(requests.len(), 7, "{requests:?}");
    assert!(
        requests
            .iter()
            .all(|captured| !captured.starts_with("DELETE /instance/")),
        "a retained server must not be deleted: {requests:?}"
    );
    Ok(())
}

/// Scenario: a 2xx attachment returns a map that cannot be verified.
///
/// Invariant: the volume may be attached, so the server is retained rather
/// than deleted, and the error reports the uncertainty.
#[rstest]
#[tokio::test]
async fn an_unverified_attachment_retains_the_server(
    backend_fixture: ScalewayBackend,
    base_request: InstanceRequest,
) -> Result<()> {
    let request = request_with_volume(&base_request);
    let plan = local_plan();
    let unverified = super::volume_attach::server_with(&serde_json::json!({
        "0": {"id": "different-root", "volume_type": "sbs_volume"},
        "1": {"id": CACHE_ID, "volume_type": "sbs_volume"},
    }));
    let (result, requests) = with_stub(
        backend_fixture,
        vec![available_volume(), created_server(), unverified],
        async |backend| {
            backend
                .create_with_plan_and_image(&request, "img-test", &plan)
                .await
        },
    )
    .await?;

    let error = result.expect_err("an unverified attachment must fail");
    assert!(
        matches!(error, ScalewayBackendError::CreateCleanupFailed { .. }),
        "{error:?}"
    );
    assert!(
        ScalewayBackend::cache_may_be_attached(&error),
        "an unverified attachment must report the cache as possibly attached"
    );
    assert_eq!(requests.len(), 3, "{requests:?}");
    assert!(
        requests
            .iter()
            .all(|captured| !captured.starts_with("DELETE /instance/")),
        "a retained server must not be deleted: {requests:?}"
    );
    Ok(())
}
