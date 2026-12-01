//! Power-on failures after the cache volume is attached.
//!
//! Deleting a server through the API also deletes its attached volumes, so the
//! power-on failure path is the branch that protects a user's cache: it must
//! detach the cache before the caller is allowed to destroy the server, and
//! leave the server running when it cannot prove the detach succeeded.

use anyhow::{Context, Result};
use rstest::rstest;

use super::{
    backend_fixture,
    handle,
    http_stub::{Reply, request_body, request_url, with_stub},
};
use crate::{
    backend::InstanceRequest,
    boot_volume::{BootVolumePlan, BootVolumeType, CompatibilityDefault},
    scaleway::{ScalewayBackend, ScalewayBackendError, lifecycle::CreatedInstance},
};

/// Canonical cache identifier: the request validator refuses any other shape.
const CACHE_ID: &str = "11111111-1111-1111-1111-111111111111";

/// A create request carrying a cache volume to attach.
fn request_with_cache() -> InstanceRequest {
    InstanceRequest::builder()
        .image_label("image")
        .instance_type("type")
        .zone("zone")
        .project_id("proj")
        .architecture("x86_64")
        .volume_id(Some(String::from(CACHE_ID)))
        .build()
        .expect("a complete request should build")
}

/// A stopped local-server response carrying exactly `volumes`.
fn server_with_volumes(
    volumes: serde_json::Value,
) -> Result<crate::scaleway::lifecycle::create::CreatedServer> {
    serde_json::from_value(serde_json::json!({
        "id": "srv-1",
        "state": "stopped",
        "allowed_actions": ["poweron"],
        "volumes": volumes,
    }))
    .context("the server fixture should decode")
}

/// A stopped local-server response that the provider will power on.
fn power_on_server() -> Result<crate::scaleway::lifecycle::create::CreatedServer> {
    server_with_volumes(serde_json::json!({
        "0": {
            "id": "vol-root",
            "size": 20_000_000_000_u64,
            "volume_type": "l_ssd",
            "boot": true,
        }
    }))
}

/// A create response whose boot-flagged root sits at index "1".
///
/// Root capture selects the boot flag, so this response is accepted as a
/// created instance; the attachment baseline must still refuse it because the
/// later detach check requires index "0".
fn root_outside_index_zero() -> Result<crate::scaleway::lifecycle::create::CreatedServer> {
    server_with_volumes(serde_json::json!({
        "1": {
            "id": "vol-root",
            "size": 20_000_000_000_u64,
            "volume_type": "l_ssd",
            "boot": true,
        }
    }))
}

/// The 20 GB local plan the fixture's root matches.
fn local_plan() -> BootVolumePlan {
    BootVolumePlan::new(
        BootVolumeType::Local,
        20_000_000_000,
        CompatibilityDefault::default(),
    )
}

/// A successful attach response carrying root and cache entries.
fn attached_map() -> Reply {
    Reply::new(
        200,
        serde_json::json!({
            "server": {
                "volumes": {
                    "0": {
                        "id": "vol-root",
                        "volume_type": "l_ssd",
                    },
                    "1": {
                        "id": CACHE_ID,
                        "volume_type": "sbs_volume",
                    }
                }
            }
        })
        .to_string(),
    )
}

/// The cache report after a successful attachment.
fn in_use_volume() -> Reply {
    Reply::new(
        200,
        include_str!("fixtures/block-volume-in-use.json").to_owned(),
    )
}

/// The cache report after a successful detachment.
fn available_volume() -> Reply {
    Reply::new(
        200,
        include_str!("fixtures/block-volume-available.json").to_owned(),
    )
}

/// A successful detach response keeping only the root entry.
fn detached_map() -> Reply {
    Reply::new(
        200,
        serde_json::json!({
            "server": {
                "volumes": {
                    "0": {
                        "id": "vol-root",
                        "volume_type": "l_ssd",
                    }
                }
            }
        })
        .to_string(),
    )
}

/// A provider rejection.
fn rejected() -> Reply { Reply::new(500, String::from(r#"{"message":"boom"}"#)) }

/// The instance read the detach performs to preserve the root entry.
fn instance_read() -> Reply {
    Reply::new(
        200,
        serde_json::json!({
            "server": {
                "id": "srv-1",
                "state": "stopped",
                "volumes": {
                    "0": {
                        "id": "vol-root",
                        "size": 20_000_000_000_u64,
                        "volume_type": "l_ssd",
                        "boot": true,
                    }
                }
            }
        })
        .to_string(),
    )
}

/// Scenario: the provider refuses the power-on after the cache is attached.
///
/// Invariant: the detach is attempted, and a successful detach leaves the
/// server deletable, so cleanup cannot take the cache with it.
#[rstest]
#[tokio::test]
async fn a_power_on_failure_detaches_the_cache(backend_fixture: ScalewayBackend) -> Result<()> {
    let server = power_on_server()?;
    let plan = local_plan();
    let replies = vec![
        attached_map(),
        in_use_volume(),
        rejected(),
        instance_read(),
        detached_map(),
        available_volume(),
    ];

    let (result, requests) = with_stub(backend_fixture, replies, async |backend| {
        let request = request_with_cache();
        let failure = backend
            .finish_created_server(CreatedInstance {
                request: &request,
                server: &server,
                plan: &plan,
                handle: handle(),
            })
            .await
            .expect_err("a refused power-on must fail the create");
        Ok::<_, ScalewayBackendError>(failure)
    })
    .await?;

    let failure = result.expect("the failure should be reported");
    assert!(
        !failure.keep_server,
        "a successful detach leaves the server deletable"
    );
    assert!(
        matches!(failure.error, ScalewayBackendError::Provider { .. }),
        "the power-on rejection must survive unchanged: {:?}",
        failure.error
    );
    let [attach, attached, action, read, detach, detached] = requests.as_slice() else {
        panic!("expected six requests, got {}", requests.len());
    };
    assert!(attach.starts_with("POST "), "{attach}");
    assert_eq!(
        request_url(attach)?.path(),
        "/instance/v1/zones/zone/servers/id/attach-volume"
    );
    assert_eq!(
        request_body(attach)?,
        serde_json::json!({"volume_id": CACHE_ID, "volume_type": "sbs_volume"})
    );
    assert!(attached.starts_with("GET /block/v1/"), "{attached}");
    assert!(action.starts_with("POST "), "{action}");
    assert_eq!(
        request_url(action)?.path(),
        "/instance/v1/zones/zone/servers/srv-1/action"
    );
    assert!(read.starts_with("GET "), "{read}");
    assert!(detach.starts_with("POST "), "{detach}");
    assert_eq!(
        request_body(detach)?,
        serde_json::json!({"volume_id": CACHE_ID})
    );
    assert!(detached.starts_with("GET /block/v1/"), "{detached}");
    Ok(())
}

/// Scenario: the provider refuses the power-on and then the detach.
///
/// Invariant: the server is kept because the cache may still be attached, and
/// the error names the cache and the retention decision.
#[rstest]
#[tokio::test]
async fn a_failed_detach_keeps_the_server_running(backend_fixture: ScalewayBackend) -> Result<()> {
    let server = power_on_server()?;
    let plan = local_plan();
    let replies = vec![
        attached_map(),
        in_use_volume(),
        rejected(),
        instance_read(),
        rejected(),
    ];

    let (result, requests) = with_stub(backend_fixture, replies, async |backend| {
        let request = request_with_cache();
        let failure = backend
            .finish_created_server(CreatedInstance {
                request: &request,
                server: &server,
                plan: &plan,
                handle: handle(),
            })
            .await
            .expect_err("a refused power-on must fail the create");
        Ok::<_, ScalewayBackendError>(failure)
    })
    .await?;

    let failure = result.expect("the failure should be reported");
    assert!(
        failure.keep_server,
        "an unproven detach must keep the server running"
    );
    let ScalewayBackendError::CreateCleanupFailed { message, source } = &failure.error else {
        panic!(
            "expected a combined cleanup failure, got {:?}",
            failure.error
        );
    };
    assert!(message.contains(CACHE_ID), "{message}");
    assert!(message.contains("left running"), "{message}");
    assert!(
        matches!(&**source, ScalewayBackendError::Provider { .. }),
        "the power-on rejection must be preserved as the source: {source:?}"
    );
    assert_eq!(requests.len(), 5, "{requests:?}");
    Ok(())
}

/// Scenario: the created root is not the entry at index "0".
///
/// Invariant: the cache is refused before any attach request is sent, because
/// a later detach would require index "0" and retain the server when it is
/// missing. Nothing was attached, so the server stays deletable.
#[rstest]
#[tokio::test]
async fn a_root_outside_index_zero_refuses_the_cache_before_attaching(
    backend_fixture: ScalewayBackend,
) -> Result<()> {
    let server = root_outside_index_zero()?;
    let plan = local_plan();
    let (result, requests) = with_stub(backend_fixture, vec![], async |backend| {
        let request = request_with_cache();
        let failure = backend
            .finish_created_server(CreatedInstance {
                request: &request,
                server: &server,
                plan: &plan,
                handle: handle(),
            })
            .await
            .expect_err("a root outside index zero must refuse the cache");
        Ok::<_, ScalewayBackendError>(failure)
    })
    .await?;

    let failure = result.expect("the refusal should be reported");
    assert!(
        !failure.keep_server,
        "no attachment was attempted, so the server is deletable"
    );
    let ScalewayBackendError::VolumeAttachmentFailed {
        status: 0, message, ..
    } = failure.error
    else {
        panic!("expected a pre-request refusal, got {:?}", failure.error);
    };
    assert!(message.contains("index 0"), "{message}");
    assert!(
        requests.is_empty(),
        "no attach POST may be sent: {requests:?}"
    );
    Ok(())
}
