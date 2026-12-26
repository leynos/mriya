//! Block Storage attachment tests through a loopback Scaleway API.
//!
//! The Instances API requires `volume_type` on an `sbs_volume` entry and
//! rejects it on a local one, so the root's own reported type decides whether
//! the field is present. These cases pin both directions.

use anyhow::{Context, Result};
use rstest::rstest;

use super::{
    backend_fixture,
    handle,
    http_stub::{Reply, only_request, request_body, with_stub},
};
use crate::{
    backend::InstanceHandle,
    boot_volume::{BootVolumeType, RootVolume},
    scaleway::ScalewayBackend,
};

/// A provider response confirming a volume patch.
fn patched() -> Reply { Reply::new(200, String::from("{}")) }

/// A Block Storage root volume, which the PATCH must label.
fn sbs_root() -> RootVolume {
    RootVolume {
        id: String::from("vol-root"),
        volume_type: BootVolumeType::Sbs,
        size_bytes: 10_000_000_000,
    }
}

/// Scenario: attaching a cache volume to an instance with an SBS root.
///
/// Invariant: both entries gain `volume_type: "sbs_volume"`, which the
/// Instances API requires for Block Storage. The cache shares the server's
/// storage family, so the root's type decides for both.
#[rstest]
#[tokio::test]
async fn attach_volume_labels_an_sbs_root(
    backend_fixture: ScalewayBackend,
    handle: InstanceHandle,
) -> Result<()> {
    let (result, requests) = with_stub(backend_fixture, vec![patched()], async |backend| {
        backend
            .attach_volume(&handle, "vol-cache", &sbs_root())
            .await
    })
    .await?;
    result?;
    assert_eq!(
        request_body(only_request(&requests)?)?,
        serde_json::json!({
            "volumes": {
                "0": {
                    "id": "vol-root",
                    "boot": true,
                    "volume_type": "sbs_volume",
                },
                "1": {
                    "id": "vol-cache",
                    "volume_type": "sbs_volume",
                },
            }
        })
    );
    Ok(())
}

/// Scenario: detaching a cache volume from an instance with an SBS root.
///
/// Invariant: detaching preserves the root entry with its Block Storage type,
/// so the provider does not reject the replacement payload for a missing type,
/// and the verification read confirms the cache is gone.
#[rstest]
#[tokio::test]
async fn detach_volume_labels_an_sbs_root(
    backend_fixture: ScalewayBackend,
    handle: InstanceHandle,
) -> Result<()> {
    let (result, requests) = with_stub(
        backend_fixture,
        vec![attached_sbs_instance(), patched(), detached_sbs_instance()],
        async |backend| backend.detach_volume(&handle, "vol-cache", "proj").await,
    )
    .await?;
    result?;
    let patch = requests.get(1).context("detachment patch missing")?;
    assert_eq!(
        request_body(patch)?,
        serde_json::json!({
            "volumes": {
                "0": {
                    "id": "vol-root",
                    "boot": true,
                    "volume_type": "sbs_volume",
                }
            }
        })
    );
    assert_eq!(requests.len(), 3, "{requests:?}");
    Ok(())
}

/// The instance fixture with the root volume reported as Block Storage.
fn attached_sbs_instance() -> Reply { sbs_instance(true) }

/// The SBS instance fixture after the cache at index `"1"` was detached.
fn detached_sbs_instance() -> Reply { sbs_instance(false) }

/// Builds the SBS-root instance fixture, retaining the cache index on request.
fn sbs_instance(with_cache: bool) -> Reply {
    let mut instance: serde_json::Value =
        serde_json::from_str(include_str!("fixtures/detach-instance.json"))
            .expect("detach fixture is JSON");
    let entry = instance
        .pointer_mut("/server/volumes/0")
        .expect("detach fixture has a root volume");
    entry["volume_type"] = serde_json::Value::String(String::from("sbs_volume"));
    if !with_cache {
        instance
            .pointer_mut("/server/volumes")
            .and_then(serde_json::Value::as_object_mut)
            .expect("detach fixture has a volumes object")
            .remove("1");
    }
    Reply::new(
        200,
        serde_json::to_string(&instance).expect("serialize fixture"),
    )
}
