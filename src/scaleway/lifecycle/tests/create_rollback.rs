//! Rollback cases for a create whose user-data step fails.
//!
//! The cache volume is not attached yet, so the workflow can stop and delete
//! the server without risking persistent storage. A running server rejects the
//! raw teardown delete, so these cases pin that the rollback powers it off and
//! confirms `stopped` first, that no attachment or power-on follows a failed
//! upload, and that a failed rollback preserves both failures.

use anyhow::{Context, Result};
use rstest::rstest;

use super::{
    backend_fixture,
    create_fixtures::{
        action_accepted,
        create_reply,
        create_reply_with_actions,
        deleted,
        empty_list,
        instance_list,
        rejected_delete,
        rejected_upload,
        request_with_user_data,
        resolved,
    },
    http_stub::{request_body, request_url, with_stub},
};
use crate::scaleway::{ScalewayBackend, ScalewayBackendError};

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
            .create_with_resolved_image(&request_with_user_data(), &resolved())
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

/// Scenario: a running server offers no action that can stop it.
///
/// Invariant: the rollback does not delete a running server blindly. Both the
/// original `UserDataFailed` and the refusal to power off are preserved, and
/// no delete is sent.
#[rstest]
#[tokio::test]
async fn a_running_server_without_a_stop_action_is_not_deleted(
    backend_fixture: ScalewayBackend,
) -> Result<()> {
    let replies = vec![create_reply_with_actions("running", &[])?];
    let (result, requests) = with_stub(backend_fixture, replies, async |backend| {
        backend
            .create_with_resolved_image(&request_with_user_data(), &resolved())
            .await
    })
    .await?;

    let error = result.expect_err("a running server cannot receive user-data");
    let ScalewayBackendError::UserDataRollbackFailed { primary, cleanup } = error else {
        panic!("expected a combined rollback failure, got {error:?}");
    };
    assert!(
        matches!(*primary, ScalewayBackendError::UserDataFailed { .. }),
        "the user-data failure must be preserved: {primary:?}"
    );
    assert_eq!(
        *cleanup,
        ScalewayBackendError::PowerOffNotAllowed {
            instance_id: String::from("srv-1"),
            state: String::from("running"),
        }
    );
    assert_eq!(requests.len(), 1, "{requests:?}");
    assert!(
        requests
            .iter()
            .all(|request| !request.starts_with("DELETE ")),
        "a server that cannot be stopped must not be deleted: {requests:?}"
    );
    Ok(())
}

/// Scenario: the server disappears while the shutdown is being confirmed.
///
/// Invariant: a vanished server needs no delete, so the rollback reports the
/// original `UserDataFailed` and sends no further delete request.
#[rstest]
#[tokio::test]
async fn a_server_that_disappears_during_shutdown_is_not_deleted(
    backend_fixture: ScalewayBackend,
) -> Result<()> {
    let replies = vec![
        create_reply("running")?,
        action_accepted(),
        // The shutdown wait finds no server on its first page.
        empty_list(),
    ];
    let (result, requests) = with_stub(backend_fixture, replies, async |backend| {
        backend
            .create_with_resolved_image(&request_with_user_data(), &resolved())
            .await
    })
    .await?;

    assert!(
        matches!(
            result.expect_err("a running server cannot receive user-data"),
            ScalewayBackendError::UserDataFailed { .. }
        ),
        "a successful rollback must return the original failure"
    );
    assert_eq!(requests.len(), 3, "{requests:?}");
    assert!(
        requests
            .iter()
            .all(|request| !request.starts_with("DELETE ")),
        "a vanished server must not be deleted: {requests:?}"
    );
    Ok(())
}

/// Scenario: the provider rejects the user-data upload.
///
/// Invariant: the original `UserDataFailed` survives a successful rollback,
/// the stopped server is deleted before anything is attached, and no power-on
/// follows.
#[rstest]
#[tokio::test]
async fn a_rejected_upload_rolls_back_the_server(backend_fixture: ScalewayBackend) -> Result<()> {
    let replies = vec![
        create_reply("stopped")?,
        rejected_upload(),
        deleted(),
        empty_list(),
    ];
    let (result, requests) = with_stub(backend_fixture, replies, async |backend| {
        backend
            .create_with_resolved_image(&request_with_user_data(), &resolved())
            .await
    })
    .await?;

    assert_eq!(
        result.expect_err("a rejected upload must fail"),
        ScalewayBackendError::UserDataFailed {
            instance_id: String::from("srv-1"),
            message: String::from(r#"{"message":"invalid user data"}"#),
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
    Ok(())
}

/// Scenario: the rollback delete is itself rejected.
///
/// Invariant: the combined error preserves both failures and says the cleanup
/// failed, so an operator knows the server may still exist.
#[rstest]
#[tokio::test]
async fn a_failed_rollback_reports_both_errors(backend_fixture: ScalewayBackend) -> Result<()> {
    let replies = vec![
        create_reply("stopped")?,
        rejected_upload(),
        rejected_delete(),
    ];
    let (result, requests) = with_stub(backend_fixture, replies, async |backend| {
        backend
            .create_with_resolved_image(&request_with_user_data(), &resolved())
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
    Ok(())
}
