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
    Reply::new(
        200,
        include_str!("fixtures/detach-instance.json").to_owned(),
    )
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
    Ok(Reply::new(200, serde_json::to_string(&instance)?))
}

/// The detach fixture with a caller-supplied entry at index `"0"`.
fn instance_with_root(entry: serde_json::Value) -> Result<Reply> {
    let mut instance: serde_json::Value =
        serde_json::from_str(include_str!("fixtures/detach-instance.json"))
            .context("detach fixture is not JSON")?;
    *instance
        .pointer_mut("/server/volumes/0")
        .context("detach fixture has no root volume")? = entry;
    Ok(Reply::new(200, serde_json::to_string(&instance)?))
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
            message: String::from("Api: denied - no such volume (status 404)"),
        }
    );
    assert_eq!(requests.len(), 1, "no PATCH may follow a rejected read");
    assert!(only_request(&requests)?.starts_with("GET "));
    Ok(())
}

/// How a case breaks the root entry the detach must preserve.
#[derive(Clone, Copy)]
enum BrokenRoot {
    /// The instance reports no volume at index `"0"` at all.
    Absent,
    /// Index `"0"` carries an entry without the fields a detach needs.
    Malformed,
}

impl BrokenRoot {
    /// Builds the instance reply this case needs.
    ///
    /// # Errors
    ///
    /// Returns the reason when the fixture cannot be read or encoded.
    fn reply(self) -> Result<Reply> {
        match self {
            Self::Absent => rootless_instance(),
            Self::Malformed => instance_with_root(serde_json::json!({"boot": true})),
        }
    }

    /// Asserts the error distinguishes this case from the other.
    fn assert_rejected(self, error: &ScalewayBackendError) {
        match self {
            Self::Absent => assert!(
                matches!(error, ScalewayBackendError::VolumeNotFound { volume_id, .. } if volume_id == "0"),
                "{error:?}"
            ),
            Self::Malformed => assert!(
                matches!(
                    error,
                    ScalewayBackendError::BootVolumeInvalid { message }
                        if message.contains("could not be decoded")
                ),
                "{error:?}"
            ),
        }
    }
}

/// Scenario: the root entry a detach must preserve is absent or malformed.
///
/// Invariant: an absent index `"0"` reports `VolumeNotFound`, while a malformed
/// one reports `BootVolumeInvalid` with the decoding reason. Both stop after
/// the read and before the PATCH, so an unexpected provider shape cannot clear
/// every index or be misreported as absence.
#[rstest]
#[case::absent(BrokenRoot::Absent)]
#[case::malformed(BrokenRoot::Malformed)]
#[tokio::test]
async fn detach_volume_rejects_a_missing_or_malformed_root_volume(
    backend_fixture: ScalewayBackend,
    handle: InstanceHandle,
    #[case] broken: BrokenRoot,
) -> Result<()> {
    let (result, requests) = with_stub(backend_fixture, vec![broken.reply()?], async |backend| {
        backend.detach_volume(&handle, "vol-cache").await
    })
    .await?;

    let error = result.expect_err("a root entry that cannot be read is not detached");
    broken.assert_rejected(&error);
    assert_eq!(requests.len(), 1, "no PATCH may follow the read");
    assert!(only_request(&requests)?.starts_with("GET "));
    Ok(())
}
