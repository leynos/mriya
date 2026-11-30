//! Detach cases for the volume lifecycle, through a loopback Scaleway API.
//!
//! Detaching must re-read the instance, keep only index `"0"`, and stop before
//! the PATCH when that entry is absent or malformed. The attach and create
//! cases remain in `volumes.rs`, which owns the shared reply helpers.

use anyhow::{Context, Result};
use rstest::rstest;

use super::{
    backend_fixture,
    handle,
    http_stub::{Reply, only_request, request_body, request_url, with_stub},
    volumes::{patched, rejected},
};
use crate::{
    backend::InstanceHandle,
    scaleway::{ScalewayBackend, ScalewayBackendError},
};

/// The single-server instance fixture whose `"0"` index is the root volume.
pub(super) fn attached_instance() -> Reply {
    Reply {
        status: 200,
        body: include_str!("fixtures/detach-instance.json").to_owned(),
    }
}

/// The same instance with every volume index removed.
fn rootless_instance() -> Result<Reply> {
    let mut instance: serde_json::Value =
        serde_json::from_str(include_str!("fixtures/detach-instance.json"))
            .context("detach fixture is not JSON")?;
    let volumes = instance
        .pointer_mut("/server/volumes")
        .context("detach fixture has no volumes")?
        .as_object_mut()
        .context("detach fixture volumes are not an object")?;
    volumes.clear();
    Ok(Reply {
        status: 200,
        body: serde_json::to_string(&instance)?,
    })
}

/// The detach fixture with a caller-supplied entry at index `"0"`.
fn instance_with_root(entry: serde_json::Value) -> Result<Reply> {
    let mut instance: serde_json::Value =
        serde_json::from_str(include_str!("fixtures/detach-instance.json"))
            .context("detach fixture is not JSON")?;
    *instance
        .pointer_mut("/server/volumes/0")
        .context("detach fixture has no root volume")? = entry;
    Ok(Reply {
        status: 200,
        body: serde_json::to_string(&instance)?,
    })
}

/// Scenario: detaching a cache volume.
///
/// Invariant: the backend reads the instance to find its current root volume,
/// then patches only index `"0"`, so detaching cannot drop the root volume.
#[rstest]
#[tokio::test]
async fn detach_volume_keeps_only_the_root_index(
    backend_fixture: ScalewayBackend,
    handle: InstanceHandle,
) -> Result<()> {
    let (result, requests) = with_stub(
        backend_fixture,
        vec![attached_instance(), patched()],
        async |backend| backend.detach_volume(&handle, "vol-cache").await,
    )
    .await?;
    result?;
    assert_eq!(requests.len(), 2);
    let read = requests.first().context("instance read missing")?;
    assert!(read.starts_with("GET "), "{read}");
    // The read is a real provider call, so it must authenticate: a loopback
    // request without the token would pass a URL-only assertion while the
    // live path returned 401.
    assert!(
        read.contains("x-auth-token: dummy"),
        "instance read must carry the configured token: {read}"
    );
    assert_eq!(
        request_url(read)?.path(),
        "/instance/v1/zones/zone/servers/id"
    );
    let patch = requests.get(1).context("detachment patch missing")?;
    assert!(patch.starts_with("PATCH "), "{patch}");
    assert_eq!(
        request_body(patch)?,
        serde_json::json!({
            "volumes": { "0": {"id": "vol-root", "boot": true} }
        })
    );
    Ok(())
}

/// Scenario: detaching when the provider rejects the instance read.
///
/// Invariant: the read's denial is reported as a provider error and no PATCH
/// follows, so a caller that cannot see the instance never rewrites its
/// volumes from an empty payload.
#[rstest]
#[tokio::test]
async fn detach_volume_reports_a_rejected_instance_read(
    backend_fixture: ScalewayBackend,
    handle: InstanceHandle,
) -> Result<()> {
    let (result, requests) = with_stub(backend_fixture, vec![rejected()], async |backend| {
        backend.detach_volume(&handle, "vol-cache").await
    })
    .await?;
    let error = result.expect_err("a rejected read cannot be detached");
    // The read's denial is a provider error, not a detachment error: the PATCH
    // never ran, so reporting `VolumeDetachFailed` would blame the wrong call.
    assert_eq!(
        error,
        ScalewayBackendError::Provider {
            message: String::from("Api: denied - no such volume"),
        }
    );
    assert_eq!(requests.len(), 1, "no PATCH may follow a rejected read");
    assert!(only_request(&requests)?.starts_with("GET "));
    Ok(())
}

/// Scenario: detaching when the instance reports no root volume.
///
/// Invariant: the detach stops with `VolumeNotFound` after the read and before
/// the PATCH, so an unexpected provider shape cannot clear every index.
#[rstest]
#[tokio::test]
async fn detach_volume_rejects_an_instance_without_a_root_volume(
    backend_fixture: ScalewayBackend,
    handle: InstanceHandle,
) -> Result<()> {
    let (result, requests) = with_stub(
        backend_fixture,
        vec![rootless_instance()?],
        async |backend| backend.detach_volume(&handle, "vol-cache").await,
    )
    .await?;
    let error = result.expect_err("an instance without a root volume cannot be detached");
    assert!(
        matches!(error, ScalewayBackendError::VolumeNotFound { ref volume_id, .. } if volume_id == "0"),
        "{error:?}"
    );
    assert_eq!(requests.len(), 1);
    Ok(())
}

/// Scenario: index `"0"` is present but malformed.
///
/// Invariant: the detach stops with `VolumeNotFound` after the read and before
/// the PATCH, so an unexpected shape cannot clear every index.
#[rstest]
#[tokio::test]
async fn detach_volume_rejects_a_malformed_root_volume(
    backend_fixture: ScalewayBackend,
    handle: InstanceHandle,
) -> Result<()> {
    let malformed = instance_with_root(serde_json::json!({"boot": true}))?;
    let (result, requests) = with_stub(backend_fixture, vec![malformed], async |backend| {
        backend.detach_volume(&handle, "vol-cache").await
    })
    .await?;

    let error = result.expect_err("a malformed root entry cannot be detached");
    assert!(
        matches!(error, ScalewayBackendError::VolumeNotFound { ref volume_id, .. } if volume_id == "0"),
        "{error:?}"
    );
    assert_eq!(requests.len(), 1);
    assert!(only_request(&requests)?.starts_with("GET "));
    Ok(())
}
