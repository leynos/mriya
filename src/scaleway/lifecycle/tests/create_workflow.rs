//! Tests for the create workflow that follows image resolution.
//!
//! These cases drive the extracted workflow directly, so the order of the
//! provider calls is observable without the SDK's image lookup. The contract
//! is: create, upload user-data when configured, attach the cache volume, then
//! power on. Rollback cases live in the sibling `create_rollback` module.

use anyhow::Result;
use rstest::rstest;

use super::{
    backend_fixture,
    create_fixtures::{
        USER_DATA,
        accepted,
        attached,
        cache_in_use,
        create_reply,
        powered_on,
        request_with_user_data,
        request_without_user_data,
        resolved,
    },
    http_stub::{CapturedRequest, request_body, request_url, with_stub},
};
use crate::scaleway::ScalewayBackend;

/// Scenario: a create configured with user-data and a cache volume.
///
/// Invariant: the provider sees create, user-data upload, cache attachment,
/// and power-on in that order. The create body carries neither rejected key,
/// and the upload sends the payload verbatim, so cloud-init sees it on the
/// first boot after the cache is in place.
#[rstest]
#[tokio::test]
async fn user_data_is_uploaded_before_attachment_and_power_on(
    backend_fixture: ScalewayBackend,
) -> Result<()> {
    let replies = vec![
        create_reply("stopped")?,
        accepted(),
        attached(),
        cache_in_use(),
        powered_on(),
    ];
    let (result, requests) = with_stub(backend_fixture, replies, async |backend| {
        backend
            .create_with_resolved_image(&request_with_user_data(), &resolved())
            .await
    })
    .await?;

    let handle = result?;
    assert_eq!(handle.id, "srv-1");
    assert_eq!(
        handle
            .boot_volume
            .as_ref()
            .map(|root| root.root.id.as_str()),
        Some("vol-root")
    );

    assert_user_data_workflow(&requests);
    Ok(())
}

/// Asserts the provider-call order and payloads for the user-data workflow.
fn assert_user_data_workflow(requests: &[String]) {
    let [create, upload, attach, status, power] = requests else {
        panic!("expected five provider calls, got {}", requests.len());
    };
    assert!(create.starts_with("POST "), "{create}");
    assert_eq!(
        request_url(create).expect("valid create URL").path(),
        "/instance/v1/zones/zone/servers"
    );
    let body = request_body(create).expect("create body is JSON");
    assert!(
        body.get("stopped").is_none(),
        "the create body must omit `stopped`: {body}"
    );
    assert!(
        body.get("cloud_init").is_none(),
        "the create body must omit `cloud_init`: {body}"
    );

    assert!(upload.starts_with("PATCH "), "{upload}");
    assert_eq!(
        request_url(upload).expect("valid upload URL").path(),
        "/instance/v1/zones/zone/servers/srv-1/user_data/cloud-init"
    );
    assert_eq!(
        CapturedRequest(upload).raw_body().expect("upload body"),
        USER_DATA
    );

    assert!(attach.starts_with("POST "), "{attach}");
    assert_eq!(
        request_url(attach).expect("valid attach URL").path(),
        "/instance/v1/zones/zone/servers/srv-1/attach-volume"
    );
    assert_eq!(
        request_body(attach).expect("attach body is JSON"),
        serde_json::json!({
            "volume_id": "11111111-1111-1111-1111-111111111111",
            "volume_type": "sbs_volume",
        })
    );

    assert!(status.starts_with("GET "), "{status}");
    assert_eq!(
        request_url(status).expect("valid status URL").path(),
        "/block/v1/zones/zone/volumes/11111111-1111-1111-1111-111111111111"
    );

    assert!(power.starts_with("POST "), "{power}");
    assert_eq!(
        request_url(power).expect("valid power URL").path(),
        "/instance/v1/zones/zone/servers/srv-1/action"
    );
}

/// Scenario: a create with a cache volume but no user-data.
///
/// Invariant: attachment and power-on still happen, and no user-data request
/// is made, so the ordinary run keeps its previous behaviour.
#[rstest]
#[tokio::test]
async fn a_create_without_user_data_skips_the_upload(
    backend_fixture: ScalewayBackend,
) -> Result<()> {
    let replies = vec![
        create_reply("stopped")?,
        attached(),
        cache_in_use(),
        powered_on(),
    ];
    let (result, requests) = with_stub(backend_fixture, replies, async |backend| {
        backend
            .create_with_resolved_image(&request_without_user_data(), &resolved())
            .await
    })
    .await?;

    result?;
    let [create, attach, status, power] = requests.as_slice() else {
        panic!("expected four provider calls, got {}", requests.len());
    };
    assert!(create.starts_with("POST "), "{create}");
    assert!(attach.starts_with("POST "), "{attach}");
    assert!(status.starts_with("GET "), "{status}");
    assert!(power.starts_with("POST "), "{power}");
    assert!(
        requests
            .iter()
            .all(|request| !request.contains("user_data")),
        "no user-data call may be made without a payload: {requests:?}"
    );
    Ok(())
}
