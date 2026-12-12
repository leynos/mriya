//! Each image storage kind reaches the create POST as the plan's provider type.
//!
//! The resolver tests and the payload tests each hold one half of the chain.
//! This module joins them: a generated image kind selects a storage type, and
//! the POST the backend actually sends carries that type at `volumes["0"]`.

use anyhow::Result;
use rstest::rstest;

use super::{
    backend_fixture,
    dual_product,
    http_stub::{Reply, only_request, request_body, with_stub},
    resolve,
    root_image,
};
use crate::{
    boot_volume::{BootVolumeRequest, BootVolumeType, ImageStorage},
    scaleway::ScalewayBackend,
};

/// A one-gigabyte image root.
const IMAGE_BYTES: u64 = 1_000_000_000;

/// A successful create response the decoder accepts.
fn created_reply() -> Reply {
    Reply::new(
        201,
        String::from(r#"{"server":{"id":"srv-1","state":"stopped"}}"#),
    )
}

/// Scenario: an image kind selects a storage type that the POST carries.
///
/// Invariant: the plan's provider identifier and the payload's
/// `volumes["0"].volume_type` agree for every image kind, so the disk that is
/// selected is the disk that is requested.
#[rstest]
#[case::local(ImageStorage::new(true, false), "l_ssd", BootVolumeType::Local)]
#[case::sbs_snapshot(ImageStorage::new(false, true), "sbs_snapshot", BootVolumeType::Sbs)]
#[case::sbs_volume(ImageStorage::new(false, true), "sbs_volume", BootVolumeType::Sbs)]
#[case::unified(ImageStorage::new(true, true), "unified", BootVolumeType::Local)]
#[tokio::test]
async fn each_image_kind_reaches_the_create_payload(
    backend_fixture: ScalewayBackend,
    #[case] storage: ImageStorage,
    #[case] volume_type: &'static str,
    #[case] expected: BootVolumeType,
) -> Result<()> {
    let image = root_image(IMAGE_BYTES, storage, volume_type);
    let plan = resolve(BootVolumeRequest::default(), &dual_product(), image)
        .expect("the default request should resolve against the dual product");
    assert_eq!(plan.volume_type, expected);

    let request = super::base_request();
    let (result, requests) = with_stub(backend_fixture, vec![created_reply()], async |backend| {
        backend
            .create_instance_stopped(
                &request,
                &super::resolved_boot("img-1", &plan),
                &super::test_ledger(),
            )
            .await
    })
    .await?;
    result.expect("the create should decode");

    let body = request_body(only_request(&requests)?)?;
    let sent = body
        .get("volumes")
        .and_then(|volumes| volumes.get("0"))
        .and_then(|boot| boot.get("volume_type"))
        .and_then(serde_json::Value::as_str)
        .expect("the payload names the boot volume type");
    assert_eq!(sent, crate::scaleway::provider_id(expected));
    Ok(())
}
