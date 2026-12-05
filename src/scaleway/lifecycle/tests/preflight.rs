//! Preflight is a read-only query against the catalogue and image list.
//!
//! The loopback stub proves the query path sends only reads: a preflight that
//! wrote anything could change the account before a plan was accepted, and a
//! request the backend already rejects locally must send nothing at all.

use anyhow::Result;
use rstest::rstest;

use super::{
    backend_fixture,
    http_stub::{Reply, request_url, with_stub},
};
use crate::{
    backend::{Backend, InstanceRequest},
    boot_volume::{BootVolumeRequest, BootVolumeType},
    scaleway::ScalewayBackend,
};

/// A request whose image, type, and boot size all resolve.
fn request(organisation_id: Option<&str>) -> InstanceRequest {
    InstanceRequest::builder()
        .image_label("label")
        .instance_type("DEV1-S")
        .zone("zone")
        .project_id("proj")
        .organisation_id(organisation_id.map(str::to_owned))
        .architecture("x86_64")
        .boot_volume(BootVolumeRequest::new(BootVolumeType::Local, 20))
        .build()
        .expect("a complete request should build")
}

/// A catalogue page returning `DEV1-S` with both storage kinds.
fn catalogue_reply() -> Reply {
    Reply::new(
        200,
        serde_json::json!({
            "servers": {
                "DEV1-S": {
                    "volumes_constraint": {
                        "min_size": 10_000_000_000_u64,
                        "max_size": 100_000_000_000_u64,
                    },
                    "per_volume_constraint": {
                        "l_ssd": {
                            "min_size": 10_000_000_000_u64,
                            "max_size": 100_000_000_000_u64,
                        }
                    },
                    "arch": "x86_64",
                    "capabilities": {"block_storage": true},
                }
            }
        })
        .to_string(),
    )
}

/// One available local image matching the request.
fn images_reply() -> Reply {
    Reply::new(
        200,
        serde_json::json!({
            "images": [{
                "id": "img-1",
                "arch": "x86_64",
                "state": "available",
                "creation_date": "2026-01-01T00:00:00Z",
                "root_volume": {
                    "size": 10_000_000_000_u64,
                    "volume_type": "l_ssd",
                }
            }]
        })
        .to_string(),
    )
}

/// The end of the image list.
fn empty_images() -> Reply { Reply::new(200, String::from(r#"{"images":[]}"#)) }

/// Scenario: a successful preflight.
///
/// Invariant: the catalogue and image list are read with GET requests only,
/// and the resolved plan is the requested local disk. A configured
/// organization identifier filters the image lookup, which is the only place
/// the backend uses it.
#[rstest]
#[case::project_only(None)]
#[case::both_identifiers(Some("org-test"))]
#[tokio::test]
async fn preflight_reads_only_the_catalogue_and_images(
    backend_fixture: ScalewayBackend,
    #[case] organisation_id: Option<&str>,
) -> Result<()> {
    let replies = vec![catalogue_reply(), images_reply(), empty_images()];

    let (result, requests) = with_stub(backend_fixture, replies, async |backend| {
        let request = request(organisation_id);
        backend.preflight(&request).await
    })
    .await?;

    let plan = result.expect("preflight should resolve");
    assert_eq!(plan.volume_type, BootVolumeType::Local);
    assert_eq!(plan.size_bytes, 20_000_000_000);

    let [catalogue, images, end] = requests.as_slice() else {
        panic!("expected three requests, got {}", requests.len());
    };
    for request in &requests {
        assert!(
            request.starts_with("GET "),
            "preflight must not write: {request}"
        );
    }
    assert_eq!(
        request_url(catalogue)?.path(),
        "/instance/v1/zones/zone/products/servers"
    );
    let _ = end;
    let images_url = request_url(images)?;
    assert_eq!(images_url.path(), "/instance/v1/zones/zone/images");
    let query: std::collections::HashMap<_, _> = images_url
        .query_pairs()
        .map(|(key, value)| (key.into_owned(), value.into_owned()))
        .collect();
    assert_eq!(query.get("project").map(String::as_str), Some("proj"));
    assert_eq!(
        query.get("organization").map(String::as_str),
        organisation_id
    );
    assert_eq!(query.get("name").map(String::as_str), Some("label"));
    assert_eq!(query.get("arch").map(String::as_str), Some("x86_64"));
    assert_eq!(query.get("page").map(String::as_str), Some("1"));
    Ok(())
}

/// Scenario: a request the backend rejects locally.
///
/// Invariant: no provider request is sent at all.
#[rstest]
#[tokio::test]
async fn a_rejected_request_makes_no_call(backend_fixture: ScalewayBackend) -> Result<()> {
    let (result, requests) = with_stub(backend_fixture, vec![], async |backend| {
        let mut request = request(None);
        request.boot_volume.size_gb = Some(0);
        backend.preflight(&request).await
    })
    .await?;

    assert!(result.is_err(), "a zero size must be refused");
    assert!(requests.is_empty(), "{requests:?}");
    Ok(())
}
