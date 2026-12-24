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

/// A create request carrying a cache volume to attach.
fn request_with_cache() -> InstanceRequest {
    InstanceRequest::builder()
        .image_label("image")
        .instance_type("type")
        .zone("zone")
        .project_id("proj")
        .architecture("x86_64")
        .volume_id(Some(String::from("vol-cache")))
        .build()
        .expect("a complete request should build")
}

/// A stopped local-server response that the provider will power on.
fn power_on_server() -> Result<crate::scaleway::lifecycle::create::CreatedServer> {
    serde_json::from_value(serde_json::json!({
        "id": "srv-1",
        "state": "stopped",
        "allowed_actions": ["poweron"],
        "volumes": {
            "0": {
                "id": "vol-root",
                "size": 20_000_000_000_u64,
                "volume_type": "l_ssd",
                "boot": true,
            }
        }
    }))
    .context("the power-on fixture should decode")
}

/// The 20 GB local plan the fixture's root matches.
fn local_plan() -> BootVolumePlan {
    BootVolumePlan::new(
        BootVolumeType::Local,
        20_000_000_000,
        CompatibilityDefault::default(),
    )
}

/// A successful reply with an empty body.
fn ok() -> Reply { Reply::new(200, String::from("{}")) }

/// A provider rejection.
fn rejected() -> Reply { Reply::new(500, String::from(r#"{"message":"boom"}"#)) }

/// The cache's Instances API read: the fixture's cache is a `b_ssd` volume.
fn instance_cache_reply() -> Reply {
    Reply::new(
        200,
        String::from(r#"{"volume":{"id":"vol-cache","volume_type":"b_ssd","zone":"zone"}}"#),
    )
}

/// The Block Storage miss and the terminal listing page that confirm it.
fn block_cache_miss() -> Vec<Reply> {
    vec![
        Reply::new(404, String::from("gone")),
        Reply::new(200, String::from(r#"{"volumes":[]}"#)),
    ]
}

/// The instance read the detach performs while the cache is still attached.
fn instance_read_with_cache() -> Reply {
    Reply::new(
        200,
        serde_json::json!({
            "server": {
                "id": "id",
                "zone": "zone",
                "project": "proj",
                "state": "stopped",
                "volumes": {
                    "0": {
                        "id": "vol-root",
                        "size": 20_000_000_000_u64,
                        "volume_type": "l_ssd",
                        "boot": true,
                    },
                    "1": {
                        "id": "vol-cache",
                        "size": 10_000_000_000_u64,
                        "volume_type": "b_ssd",
                    }
                }
            }
        })
        .to_string(),
    )
}

/// The instance read-back after the cache was detached.
fn instance_read_detached() -> Reply {
    Reply::new(
        200,
        serde_json::json!({
            "server": {
                "id": "id",
                "zone": "zone",
                "project": "proj",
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
/// Invariant: the detach is attempted, the read-back confirms the cache is
/// gone, and only then is the server left deletable, so cleanup cannot take
/// the cache with it.
#[rstest]
#[tokio::test]
async fn a_power_on_failure_detaches_the_cache(backend_fixture: ScalewayBackend) -> Result<()> {
    let server = power_on_server()?;
    let plan = local_plan();
    let mut replies = vec![instance_cache_reply()];
    replies.extend(block_cache_miss());
    replies.extend([
        ok(),
        rejected(),
        instance_read_with_cache(),
        ok(),
        instance_read_detached(),
    ]);

    let (result, requests) = with_stub(backend_fixture, replies, async |backend| {
        let request = request_with_cache();
        let failure = backend
            .finish_created_server(
                CreatedInstance {
                    request: &request,
                    server: &server,
                    plan: &plan,
                    handle: handle(),
                },
                &super::test_ledger(),
            )
            .await
            .expect_err("a refused power-on must fail the create");
        Ok::<_, ScalewayBackendError>(failure)
    })
    .await?;

    let failure = result.expect("the failure should be reported");
    assert!(
        !failure.keep_server,
        "a verified detach leaves the server deletable"
    );
    assert!(
        matches!(failure.error, ScalewayBackendError::Provider { .. }),
        "the power-on rejection must survive unchanged: {:?}",
        failure.error
    );
    let [
        instance_read,
        block_read,
        block_list,
        attach,
        action,
        read,
        detach,
        verify,
    ] = requests.as_slice()
    else {
        panic!("expected eight requests, got {}", requests.len());
    };
    assert_eq!(
        request_url(instance_read)?.path(),
        "/instance/v1/zones/zone/volumes/vol-cache"
    );
    assert_eq!(
        request_url(block_read)?.path(),
        "/block/v1/zones/zone/volumes/vol-cache"
    );
    assert_eq!(
        request_url(block_list)?.path(),
        "/block/v1/zones/zone/volumes"
    );
    assert!(attach.starts_with("PATCH "), "{attach}");
    assert!(action.starts_with("POST "), "{action}");
    assert_eq!(
        request_url(action)?.path(),
        "/instance/v1/zones/zone/servers/srv-1/action"
    );
    assert!(read.starts_with("GET "), "{read}");
    assert!(detach.starts_with("PATCH "), "{detach}");
    assert!(verify.starts_with("GET "), "{verify}");

    let body = request_body(detach)?;
    let volumes = body
        .get("volumes")
        .and_then(serde_json::Value::as_object)
        .expect("the detach payload carries a volumes object");
    assert_eq!(
        volumes.keys().collect::<Vec<_>>(),
        vec!["0"],
        "only the root volume may remain in the detach payload"
    );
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
    let mut replies = vec![instance_cache_reply()];
    replies.extend(block_cache_miss());
    replies.extend([ok(), rejected(), instance_read_with_cache(), rejected()]);

    let (result, requests) = with_stub(backend_fixture, replies, async |backend| {
        let request = request_with_cache();
        let failure = backend
            .finish_created_server(
                CreatedInstance {
                    request: &request,
                    server: &server,
                    plan: &plan,
                    handle: handle(),
                },
                &super::test_ledger(),
            )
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
    assert!(message.contains("vol-cache"), "{message}");
    assert!(message.contains("left running"), "{message}");
    assert!(
        matches!(&**source, ScalewayBackendError::Provider { .. }),
        "the power-on rejection must be preserved as the source: {source:?}"
    );
    assert_eq!(requests.len(), 7, "{requests:?}");
    Ok(())
}

/// Scenario: the provider accepts the detach PATCH but the read-back still
/// reports the cache attached.
///
/// Invariant: the failed create keeps the server and sends no DELETE, because
/// deleting it could take the still-attached cache with it.
#[rstest]
#[tokio::test]
async fn a_detach_that_is_not_verified_keeps_the_server_running(
    backend_fixture: ScalewayBackend,
) -> Result<()> {
    let server = power_on_server()?;
    let plan = local_plan();
    let mut replies = vec![instance_cache_reply()];
    replies.extend(block_cache_miss());
    replies.extend([
        ok(),
        rejected(),
        instance_read_with_cache(),
        ok(),
        instance_read_with_cache(),
    ]);

    let (result, requests) = with_stub(backend_fixture, replies, async |backend| {
        let request = request_with_cache();
        let failure = backend
            .finish_created_server(
                CreatedInstance {
                    request: &request,
                    server: &server,
                    plan: &plan,
                    handle: handle(),
                },
                &super::test_ledger(),
            )
            .await
            .expect_err("a refused power-on must fail the create");
        Ok::<_, ScalewayBackendError>(failure)
    })
    .await?;

    let failure = result.expect("the failed create must report a combined error");
    assert!(
        failure.keep_server,
        "an unverified detach must keep the server running"
    );
    let ScalewayBackendError::CreateCleanupFailed { message, source } = &failure.error else {
        panic!(
            "expected a combined cleanup failure, got {:?}",
            failure.error
        );
    };
    assert!(message.contains("vol-cache"), "{message}");
    assert!(message.contains("left running"), "{message}");
    assert!(
        matches!(&**source, ScalewayBackendError::Provider { .. }),
        "the power-on rejection must be preserved as the source: {source:?}"
    );
    assert_eq!(requests.len(), 8, "{requests:?}");
    assert!(
        !requests
            .iter()
            .any(|request| request.starts_with("DELETE ")),
        "an unverified detach must not delete the server: {requests:?}"
    );
    Ok(())
}
