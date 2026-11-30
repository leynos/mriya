//! Rollback cases for a create whose user-data step fails.
//!
//! The cache volume is not attached yet, so the workflow can delete the server
//! without risking persistent storage. These cases pin that no attachment or
//! power-on follows a failed upload, that the delete is confirmed gone, and
//! that a failed rollback preserves both failures.

use anyhow::{Context, Result};
use rstest::rstest;

use super::{
    backend_fixture,
    create_fixtures::{
        create_reply,
        deleted,
        empty_list,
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
/// Invariant: the upload is refused before any PATCH or power-on, the server
/// is deleted and confirmed gone, and the original `UserDataFailed` names the
/// state that made the request unsafe.
#[rstest]
#[tokio::test]
async fn a_running_create_with_user_data_is_rolled_back(
    backend_fixture: ScalewayBackend,
) -> Result<()> {
    let replies = vec![create_reply("running")?, deleted(), empty_list()];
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

    let [create, delete, list] = requests.as_slice() else {
        panic!("expected create, delete, and list, got {}", requests.len());
    };
    assert!(create.starts_with("POST "), "{create}");
    assert!(delete.starts_with("DELETE "), "{delete}");
    assert_eq!(
        request_url(delete)?.path(),
        "/instance/v1/zones/zone/servers/srv-1"
    );
    assert!(list.starts_with("GET "), "{list}");
    assert!(
        requests
            .iter()
            .all(|request| !request.contains("user_data") && !request.contains("/action")),
        "no upload or power-on may follow the refusal: {requests:?}"
    );
    Ok(())
}

/// Scenario: the provider rejects the user-data upload.
///
/// Invariant: the original `UserDataFailed` survives a successful rollback,
/// the server is deleted before anything is attached, and no power-on follows.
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

    let [create, upload, delete, list] = requests.as_slice() else {
        panic!("expected four provider calls, got {}", requests.len());
    };
    assert!(create.starts_with("POST "), "{create}");
    assert!(upload.starts_with("PATCH "), "{upload}");
    assert!(delete.starts_with("DELETE "), "{delete}");
    assert!(list.starts_with("GET "), "{list}");
    assert!(
        requests.iter().all(|request| !request.contains("/action")),
        "no power-on may follow a rejected upload: {requests:?}"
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
