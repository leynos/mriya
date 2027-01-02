//! Attachment cleanup and Block Storage transport cases.
//!
//! A real attachment PATCH through `finish_created_server` decides whether the
//! server may be deleted: any 4xx permits cleanup, even with a truncated error
//! body, while a 5xx, final 3xx or withheld response retains the server. Block
//! Storage transport and body-read failures map to `Provider`.

use std::time::Duration;

use anyhow::{Context, Result};
use rstest::rstest;
use tokio::time::timeout;

use super::{
    backend_fixture,
    http_stub::{Reply, with_stub},
    instances::local_plan,
    root_volume::{sbs_plan, sbs_server},
    test_ledger,
};
use crate::{
    backend::{InstanceHandle, InstanceRequest},
    scaleway::{ScalewayBackend, ScalewayBackendError},
};

/// A truncated error body advertising more bytes than the stub sends.
fn truncated_error(status: u16) -> Reply {
    Reply::new(status, String::from(r#"{"message":"partial"}"#)).interrupted(16)
}

/// The three cache-family reads the attach performs before its PATCH: the
/// Instances row proves the cache, and the Block Storage miss and empty list
/// confirm the identifier belongs to the Instances API.
fn cache_family_replies() -> Vec<Reply> {
    vec![
        Reply::new(
            200,
            String::from(r#"{"volume":{"id":"vol-cache","volume_type":"b_ssd","zone":"zone"}}"#),
        ),
        Reply::new(404, String::from("gone")),
        Reply::new(200, String::from(r#"{"volumes":[]}"#)),
    ]
}

/// The request carrying a cache volume for attach cases.
fn cache_request() -> InstanceRequest {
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

/// Scenario: an attachment PATCH that succeeds, or fails with a client error,
/// permits cleanup.
///
/// Invariant: the HTTP status decides cleanup, even when the error body cannot
/// be read. A real 4xx PATCH through `finish_created_server`, readable or
/// truncated, marks the server for cleanup and `clean_up_after_failed_create`
/// issues the DELETE, while a 5xx, final 3xx, withheld response or truncated
/// 5xx error body retains the server and sends no DELETE.
#[rstest]
#[case::last_redirect(Reply::new(399, "redirect"), false)]
#[case::first_client_error(Reply::new(400, "bad request"), true)]
#[case::client_error(Reply::new(409, "conflict"), true)]
#[case::last_client_error(Reply::new(499, "client error"), true)]
#[case::first_server_error(Reply::new(500, "boom"), false)]
#[case::redirect(Reply::new(302, "moved"), false)]
#[case::truncated_client_error(truncated_error(409), true)]
#[case::truncated_server_error(truncated_error(503), false)]
#[tokio::test]
async fn attachment_failure_cleanup_follows_the_real_patch_status(
    backend_fixture: ScalewayBackend,
    #[case] reply: Reply,
    #[case] expect_delete: bool,
) -> Result<()> {
    let expected_status = reply.status;
    let mut replies = cache_family_replies();
    replies.push(reply);
    if expect_delete {
        replies.push(Reply::new(204, String::new()));
    }
    let (result, requests) = with_stub(backend_fixture, replies, async |backend| {
        let request = cache_request();
        let server = super::root_volume::local_server().expect("local server fixture");
        let plan = local_plan();
        let failure = backend
            .finish_created_server(
                crate::scaleway::lifecycle::CreatedInstance {
                    request: &request,
                    server: &server,
                    plan: &plan,
                    handle: InstanceHandle {
                        id: String::from("srv-1"),
                        zone: String::from("zone"),
                        boot_volume: None,
                        provisioned: None,
                    },
                },
                &test_ledger(),
            )
            .await
            .expect_err("the PATCH must fail");
        Ok::<_, ScalewayBackendError>(backend.clean_up_after_failed_create(failure).await)
    })
    .await?;
    let error = result.expect("cleanup must report its outcome");
    if expect_delete {
        assert!(
            matches!(
                error,
                ScalewayBackendError::VolumeAttachmentFailed { status, .. }
                    if status == expected_status
            ),
            "expected the original attachment failure, got {error:?}"
        );
        assert_eq!(requests.len(), 5, "{requests:?}");
        assert!(
            requests
                .last()
                .is_some_and(|request| request.starts_with("DELETE ")),
            "{requests:?}"
        );
    } else {
        assert!(
            matches!(error, ScalewayBackendError::CreateCleanupFailed { .. }),
            "expected a retained-server cleanup failure, got {error:?}"
        );
        assert_eq!(
            requests.len(),
            4,
            "no DELETE may follow an uncertain attach"
        );
    }
    Ok(())
}

/// Scenario: a withheld attachment PATCH times out and retains the server.
///
/// Invariant: the paused clock reaches the shared deadline, the error is a
/// `Provider` with `Request:`, and cleanup sends no DELETE because the PATCH
/// may have committed.
#[rstest]
#[tokio::test]
async fn a_withheld_attachment_patch_retains_the_server(
    backend_fixture: ScalewayBackend,
) -> Result<()> {
    let mut backend = backend_fixture;
    let mut replies = cache_family_replies();
    replies.push(Reply::withheld());
    let stub = super::http_stub::StubApi::start(replies).await?;
    backend.instance_api_base.clone_from(&stub.base_url);
    backend.block_api_base.clone_from(&stub.block_base_url);
    let request = cache_request();
    let server = super::root_volume::local_server().expect("local server fixture");
    let plan = local_plan();
    let mut call = tokio::spawn(async move {
        let failure = backend
            .finish_created_server(
                crate::scaleway::lifecycle::CreatedInstance {
                    request: &request,
                    server: &server,
                    plan: &plan,
                    handle: InstanceHandle {
                        id: String::from("srv-1"),
                        zone: String::from("zone"),
                        boot_volume: None,
                        provisioned: None,
                    },
                },
                &test_ledger(),
            )
            .await
            .expect_err("the withheld PATCH must fail");
        assert!(failure.keep_server, "a timeout must retain the server");
        backend.clean_up_after_failed_create(failure).await
    });
    stub.wait_for_requests(4).await?;
    // Pause only after the request is captured so socket work cannot let the
    // clock auto-advance before the production deadline is armed.
    tokio::time::pause();
    tokio::time::advance(crate::scaleway::lifecycle::HTTP_TIMEOUT + Duration::from_secs(1)).await;
    let outcome = timeout(Duration::from_secs(2), &mut call)
        .await
        .context("the PATCH should time out at its deadline")?
        .context("the call task should not panic")?;
    assert!(
        matches!(
            outcome,
            ScalewayBackendError::CreateCleanupFailed { ref source, .. }
                if matches!(
                    &**source,
                    ScalewayBackendError::CreateCleanupFailed { source: inner, .. }
                        if matches!(&**inner, ScalewayBackendError::Provider { message } if message.starts_with("Request:"))
                )
        ),
        "expected a retained-server provider timeout, got {outcome:?}"
    );
    assert_eq!(
        stub.requests().len(),
        4,
        "no DELETE may follow a withheld PATCH"
    );
    stub.shutdown().await;
    Ok(())
}

/// Scenario: a Block Storage read body is truncated mid-transfer.
///
/// Invariant: a truncated 2xx body maps to `Provider` with `Request:`, while a
/// malformed 2xx body maps to `BlockVolumeReadFailed` in the read-error
/// suite.
#[rstest]
#[tokio::test]
async fn block_read_truncation_maps_to_provider(backend_fixture: ScalewayBackend) -> Result<()> {
    let server = sbs_server().expect("the SBS fixture should decode");
    let truncated = Reply::new(200, String::new()).interrupted(16);
    let (result, _) = with_stub(backend_fixture, vec![truncated], async |backend| {
        backend
            .verify_root_volume(&server, "zone", &sbs_plan())
            .await
            .map(drop)
    })
    .await?;
    let error = result.expect_err("a truncated Block Storage body must fail");
    assert!(
        matches!(&error, ScalewayBackendError::Provider { message } if message.starts_with("Request:")),
        "{error:?}"
    );
    Ok(())
}

/// Scenario: a retained server is observed for a bounded window after cleanup.
///
/// Invariant: no further request arrives, proving the cleanup path did not
/// issue a DELETE even after the call returned.
#[rstest]
#[tokio::test]
async fn a_retained_server_receives_no_late_delete(backend_fixture: ScalewayBackend) -> Result<()> {
    let mut backend = backend_fixture;
    let mut replies = cache_family_replies();
    replies.push(Reply::new(500, "boom"));
    let stub = super::http_stub::StubApi::start(replies).await?;
    backend.instance_api_base.clone_from(&stub.base_url);
    backend.block_api_base.clone_from(&stub.block_base_url);
    let request = cache_request();
    let server = super::root_volume::local_server().expect("local server fixture");
    let plan = local_plan();
    let failure = backend
        .finish_created_server(
            crate::scaleway::lifecycle::CreatedInstance {
                request: &request,
                server: &server,
                plan: &plan,
                handle: InstanceHandle {
                    id: String::from("srv-1"),
                    zone: String::from("zone"),
                    boot_volume: None,
                    provisioned: None,
                },
            },
            &test_ledger(),
        )
        .await
        .expect_err("a 500 PATCH must fail");
    let error = backend.clean_up_after_failed_create(failure).await;
    assert!(
        matches!(error, ScalewayBackendError::CreateCleanupFailed { .. }),
        "{error:?}"
    );
    let requests = stub
        .observe_no_further_requests(std::time::Duration::from_millis(50))
        .await?;
    assert_eq!(requests.len(), 4, "{requests:?}");
    assert!(
        requests
            .last()
            .is_some_and(|captured| captured.starts_with("PATCH ")),
        "{requests:?}"
    );
    stub.shutdown().await;
    Ok(())
}

/// Scenario: a Block Storage read cannot connect to the provider.
///
/// Invariant: a transport failure maps to `Provider` with `Request:` rather
/// than `BlockVolumeReadFailed`, because no provider response was received.
#[rstest]
#[tokio::test]
async fn block_read_transport_failure_maps_to_provider(
    mut backend_fixture: ScalewayBackend,
) -> Result<()> {
    let stub = super::http_stub::StubApi::start(vec![]).await?;
    let block_base_url = stub.block_base_url.clone();
    stub.shutdown().await;
    backend_fixture.block_api_base = block_base_url;
    let server = sbs_server().expect("the SBS fixture should decode");
    let error = backend_fixture
        .verify_root_volume(&server, "zone", &sbs_plan())
        .await
        .expect_err("a connection failure must fail");
    assert!(
        matches!(&error, ScalewayBackendError::Provider { message } if message.starts_with("Request:")),
        "{error:?}"
    );
    Ok(())
}
