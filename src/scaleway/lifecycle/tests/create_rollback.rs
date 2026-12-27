//! Rollback cases for a create whose user-data step fails.
//!
//! The cache volume is not attached yet, so the workflow can stop and delete
//! the server without risking persistent storage. The canonical case powers a
//! running server off and confirms `stopped` before deleting it. The others
//! pin that no attachment or power-on follows a failed upload, that a failed
//! rollback preserves both failures, and that the lifecycle sink sees every
//! teardown outcome. Shutdown-wait edge cases live in the sibling
//! `create_shutdown` module.

use std::sync::Arc;

use anyhow::{Context, Result};
use rstest::rstest;

use super::{
    backend_fixture,
    cleanup_flow::cleanup_with,
    create_fixtures::{
        action_accepted,
        create_reply,
        create_reply_with_public_ip_list,
        deleted,
        empty_list,
        instance_list,
        rejected_delete,
        rejected_upload,
        request_with_user_data,
        resolved,
    },
    http_stub::{Reply, request_body, request_url, with_stub},
};
use crate::{
    bench::lifecycle::{LifecycleEvent, RecordingSink},
    ownership::{Disposition, ResourceKind, ResourceRef},
    scaleway::{ScalewayBackend, ScalewayBackendError},
};

/// Scenario: the provider returns a running server for a user-data request.
///
/// Invariant: the upload is refused before any PATCH, the server is powered
/// off and confirmed stopped before the delete, and the original
/// `UserDataFailed` names the state that made the request unsafe.
#[rstest]
#[tokio::test]
async fn a_running_create_with_user_data_is_stopped_before_deletion(
    backend_fixture: ScalewayBackend,
) -> Result<()> {
    let replies = vec![
        create_reply("running")?,
        action_accepted(),
        instance_list("stopped"),
        // The list read confirms the end of pagination on a second page.
        empty_list(),
        deleted(),
        empty_list(),
    ];
    let (result, requests) = with_stub(backend_fixture, replies, async |backend| {
        backend
            .create_with_resolved_image(
                &request_with_user_data(),
                &resolved(),
                &super::test_ledger(),
            )
            .await
    })
    .await?;

    let error = result.expect_err("a running server cannot receive user-data");
    let ScalewayBackendError::UserDataFailed {
        instance_id,
        message,
    } = error
    else {
        panic!("expected UserDataFailed, got {error:?}");
    };
    assert_eq!(instance_id, "srv-1");
    assert!(message.contains("running"), "{message}");

    let [
        create,
        power_off,
        read_stopped,
        read_stopped_tail,
        delete,
        gone,
    ] = requests.as_slice()
    else {
        panic!("expected six provider calls, got {}", requests.len());
    };
    assert!(create.starts_with("POST "), "{create}");
    assert!(power_off.starts_with("POST "), "{power_off}");
    assert_eq!(
        request_url(power_off)?.path(),
        "/instance/v1/zones/zone/servers/srv-1/action"
    );
    assert_eq!(
        request_body(power_off)?,
        serde_json::json!({"action": "poweroff"})
    );
    assert!(read_stopped.starts_with("GET "), "{read_stopped}");
    assert!(read_stopped_tail.starts_with("GET "), "{read_stopped_tail}");
    assert!(delete.starts_with("DELETE "), "{delete}");
    assert_eq!(
        request_url(delete)?.path(),
        "/instance/v1/zones/zone/servers/srv-1"
    );
    assert!(gone.starts_with("GET "), "{gone}");
    assert!(
        requests
            .iter()
            .all(|request| !request.contains("user_data")),
        "no upload may follow the state refusal: {requests:?}"
    );
    Ok(())
}

/// Scenario: the provider rejects the user-data upload.
///
/// Invariant: the original `UserDataFailed` survives a successful rollback,
/// the stopped server is deleted before anything is attached, no power-on
/// follows, and the lifecycle sink records the verified teardown.
#[rstest]
#[tokio::test]
async fn a_rejected_upload_rolls_back_the_server(backend_fixture: ScalewayBackend) -> Result<()> {
    let replies = vec![
        create_reply("stopped")?,
        rejected_upload(),
        deleted(),
        empty_list(),
    ];
    let sink = Arc::new(RecordingSink::default());
    let observed = backend_fixture.with_lifecycle_sink(sink.clone());
    let (result, requests) = with_stub(observed, replies, async |backend| {
        backend
            .create_with_resolved_image(
                &request_with_user_data(),
                &resolved(),
                &super::test_ledger(),
            )
            .await
    })
    .await?;

    assert_eq!(
        result.expect_err("a rejected upload must fail"),
        ScalewayBackendError::UserDataFailed {
            instance_id: String::from("srv-1"),
            message: String::from(r#"status 400: {"message":"invalid user data"}"#),
        }
    );

    let [create, upload, delete, gone] = requests.as_slice() else {
        panic!("expected four provider calls, got {}", requests.len());
    };
    assert!(create.starts_with("POST "), "{create}");
    assert!(upload.starts_with("PATCH "), "{upload}");
    assert!(delete.starts_with("DELETE "), "{delete}");
    assert!(gone.starts_with("GET "), "{gone}");
    assert!(
        requests.iter().all(|request| !request.contains("/action")),
        "no lifecycle action may follow a stopped upload failure: {requests:?}"
    );
    let attach_payloads = requests
        .iter()
        .filter(|request| request.starts_with("PATCH "))
        .filter_map(|request| request_body(request).ok())
        .filter(|body| body.get("volumes").is_some())
        .count();
    assert_eq!(attach_payloads, 0, "no cache may be attached: {requests:?}");
    assert_eq!(
        sink.events(),
        vec![
            LifecycleEvent::ResourceCreated {
                provider: String::from("scaleway"),
                resource_id: String::from("srv-1"),
                location: String::from("zone"),
                product: String::from("type"),
            },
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

/// Scenario: the rollback delete is itself rejected.
///
/// Invariant: the combined error preserves both failures and says the cleanup
/// failed, the sink records an unverified teardown, and an operator knows the
/// server may still exist.
#[rstest]
#[tokio::test]
async fn a_failed_rollback_reports_both_errors(backend_fixture: ScalewayBackend) -> Result<()> {
    let replies = vec![
        create_reply("stopped")?,
        rejected_upload(),
        rejected_delete(),
    ];
    let sink = Arc::new(RecordingSink::default());
    let observed = backend_fixture.with_lifecycle_sink(sink.clone());
    let (result, requests) = with_stub(observed, replies, async |backend| {
        backend
            .create_with_resolved_image(
                &request_with_user_data(),
                &resolved(),
                &super::test_ledger(),
            )
            .await
    })
    .await?;

    let error = result.expect_err("a rejected upload must fail");
    assert!(error.to_string().contains("cleanup also failed"), "{error}");
    let ScalewayBackendError::UserDataRollbackFailed { primary, cleanup } = error else {
        panic!("expected a combined rollback failure, got {error:?}");
    };
    assert!(
        matches!(
            *primary,
            ScalewayBackendError::UserDataFailed { ref instance_id, .. }
                if instance_id == "srv-1"
        ),
        "the upload failure must be preserved: {primary:?}"
    );
    assert!(
        matches!(*cleanup, ScalewayBackendError::Provider { .. }),
        "the delete failure must be preserved: {cleanup:?}"
    );
    assert_eq!(requests.len(), 3, "{requests:?}");
    let delete = requests.get(2).context("the delete request is missing")?;
    assert!(delete.starts_with("DELETE "), "{delete}");
    let events = sink.events();
    assert!(
        matches!(
            events.as_slice(),
            [
                LifecycleEvent::ResourceCreated { .. },
                LifecycleEvent::TeardownRequested { .. },
                LifecycleEvent::TeardownUnverified {
                    resource_id,
                    ..
                }
            ] if resource_id == "srv-1"
        ),
        "the failed rollback must report an unverified teardown: {events:?}"
    );
    Ok(())
}

/// Scenario: a create reports its public address only in `public_ips`, then
/// its user-data failure deletes the server directly.
///
/// Invariant: the address is durable before that delete, so a later cleanup
/// releases a surviving owned address instead of having no identifier for it.
#[rstest]
#[tokio::test]
async fn a_list_reported_public_ip_is_recorded_before_the_rollback_delete(
    backend_fixture: ScalewayBackend,
) -> Result<()> {
    let ledger = super::test_ledger();
    let replies = vec![
        create_reply_with_public_ip_list("running", &["poweroff"])?,
        action_accepted(),
        instance_list("stopped"),
        empty_list(),
        deleted(),
        empty_list(),
    ];
    let (result, _requests) = with_stub(backend_fixture.clone(), replies, async |backend| {
        backend
            .create_with_resolved_image(&request_with_user_data(), &resolved(), &ledger)
            .await
    })
    .await?;
    result.expect_err("a running server cannot receive user-data");

    assert_eq!(
        ledger
            .find(ResourceKind::PublicIp, "ip-list")
            .map(|entry| entry.disposition),
        Some(Disposition::Owned),
        "the list-reported address must be durable before the direct delete"
    );

    let ip = r#"{"ip":{"id":"ip-list","address":"192.0.2.10","dynamic":true}}"#;
    let cleanup_replies = vec![
        Reply::new(404, "gone"),
        Reply::new(200, r#"{"servers":[]}"#),
        Reply::new(404, "gone"),
        Reply::new(200, r#"{"volumes":[]}"#),
        Reply::new(200, r#"{"volumes":[]}"#),
        Reply::new(200, ip),
        Reply::new(204, ""),
        Reply::new(404, "gone"),
        Reply::new(200, r#"{"ips":[]}"#),
    ];
    let (cleaned, cleanup_requests) =
        cleanup_with(backend_fixture, &ledger, cleanup_replies).await?;
    let report = cleaned.expect("the recorded address and root are cleaned up");

    assert!(
        report
            .removed
            .contains(&ResourceRef::public_ip("ip-list", "zone", true)),
        "the surviving owned address must be removed: {report:?}"
    );
    assert!(
        cleanup_requests
            .iter()
            .any(|request| request.starts_with("DELETE /instance/v1/zones/zone/ips/ip-list")),
        "cleanup must use the recorded list identifier: {cleanup_requests:?}"
    );
    Ok(())
}
