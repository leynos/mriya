//! Tests for the create workflow that follows image resolution.
//!
//! These cases drive the extracted workflow directly, so the order of the
//! provider calls is observable without repeating the image lookup. The contract
//! is: create, upload user-data when configured, attach the cache volume, then
//! power on. Rollback cases live in the sibling `create_rollback` module.

use anyhow::Result;
use rstest::rstest;

use super::{
    backend_fixture,
    create_fixtures::{
        USER_DATA,
        accepted,
        create_reply,
        patched,
        powered_on,
        request_with_user_data,
        request_without_user_data,
        resolved,
    },
    http_stub::{CapturedRequest, Reply, request_body, request_url, with_stub},
};
use crate::scaleway::ScalewayBackend;

/// The cache's Instances API read: this fixture's cache is a `b_ssd` volume.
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

/// Scenario: a create configured with user-data and a cache volume.
///
/// Invariant: the provider sees create, user-data upload, the cache's
/// family-proving reads, cache attachment, and power-on in that order. The
/// create body carries neither rejected key, and the upload sends the payload
/// verbatim, so cloud-init sees it on the first boot after the cache is in
/// place.
#[rstest]
#[tokio::test]
async fn user_data_is_uploaded_before_attachment_and_power_on(
    backend_fixture: ScalewayBackend,
) -> Result<()> {
    let mut replies = vec![create_reply("stopped")?, accepted(), instance_cache_reply()];
    replies.extend(block_cache_miss());
    replies.extend([patched(), powered_on()]);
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

    let handle = result?;
    assert_eq!(handle.id, "srv-1");
    assert_eq!(
        handle
            .boot_volume
            .as_ref()
            .map(|root| root.root.id.as_str()),
        Some("vol-root")
    );

    let [
        create,
        upload,
        instance_read,
        block_read,
        block_list,
        attach,
        power,
    ] = requests.as_slice()
    else {
        panic!("expected seven provider calls, got {}", requests.len());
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
    assert!(create.starts_with("POST "), "{create}");
    assert_eq!(
        request_url(create)?.path(),
        "/instance/v1/zones/zone/servers"
    );
    let body = request_body(create)?;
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
        request_url(upload)?.path(),
        "/instance/v1/zones/zone/servers/srv-1/user_data/cloud-init"
    );
    assert_eq!(CapturedRequest(upload).raw_body()?, USER_DATA);

    assert!(attach.starts_with("PATCH "), "{attach}");
    assert_eq!(
        request_url(attach)?.path(),
        "/instance/v1/zones/zone/servers/srv-1"
    );

    assert!(power.starts_with("POST "), "{power}");
    assert_eq!(
        request_url(power)?.path(),
        "/instance/v1/zones/zone/servers/srv-1/action"
    );
    Ok(())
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
    let mut replies = vec![create_reply("stopped")?, instance_cache_reply()];
    replies.extend(block_cache_miss());
    replies.extend([patched(), powered_on()]);
    let (result, requests) = with_stub(backend_fixture, replies, async |backend| {
        backend
            .create_with_resolved_image(
                &request_without_user_data(),
                &resolved(),
                &super::test_ledger(),
            )
            .await
    })
    .await?;

    result?;
    let [create, instance_read, block_read, block_list, attach, power] = requests.as_slice() else {
        panic!("expected six provider calls, got {}", requests.len());
    };
    assert!(create.starts_with("POST "), "{create}");
    assert!(instance_read.starts_with("GET "), "{instance_read}");
    assert!(block_read.starts_with("GET "), "{block_read}");
    assert!(block_list.starts_with("GET "), "{block_list}");
    assert!(attach.starts_with("PATCH "), "{attach}");
    assert!(power.starts_with("POST "), "{power}");
    assert!(
        requests
            .iter()
            .all(|request| !request.contains("user_data")),
        "no user-data call may be made without a payload: {requests:?}"
    );
    Ok(())
}
