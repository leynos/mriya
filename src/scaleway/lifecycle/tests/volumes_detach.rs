//! Detach cases for the volume lifecycle, through a loopback Scaleway API.
//!
//! Detaching must re-read the instance, keep only index `"0"`, and stop before
//! the PATCH when that entry is absent or malformed. After the PATCH it must
//! read the instance again and prove the volume is no longer attached. The
//! attach and create cases remain in `volumes.rs`, which owns the shared reply
//! helpers.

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

/// The instance fixture after the cache at index `"1"` was detached.
pub(super) fn detached_instance() -> Result<Reply> {
    let mut instance: serde_json::Value =
        serde_json::from_str(include_str!("fixtures/detach-instance.json"))
            .context("detach fixture is not JSON")?;
    let volumes = instance
        .pointer_mut("/server/volumes")
        .context("detach fixture has no volumes")?
        .as_object_mut()
        .context("detach fixture volumes are not an object")?;
    volumes.remove("1");
    Ok(Reply::new(200, serde_json::to_string(&instance)?))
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
/// patches only index `"0"`, and reads again to confirm the cache is gone, so
/// a caller can delete the server without taking the cache with it.
#[rstest]
#[tokio::test]
async fn detach_volume_keeps_only_the_root_index(
    backend_fixture: ScalewayBackend,
    handle: InstanceHandle,
) -> Result<()> {
    let (result, requests) = with_stub(
        backend_fixture,
        vec![attached_instance(), patched(), detached_instance()?],
        async |backend| backend.detach_volume(&handle, "vol-cache", "proj").await,
    )
    .await?;
    result?;
    assert_eq!(requests.len(), 3);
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
    let verify = requests
        .get(2)
        .context("detach verification read missing")?;
    assert!(verify.starts_with("GET "), "{verify}");
    assert_eq!(
        request_url(verify)?.path(),
        "/instance/v1/zones/zone/servers/id"
    );
    Ok(())
}

/// Scenario: the provider accepts the detach PATCH but still reports the cache
/// attached on the verification read.
///
/// Invariant: the detach is not reported as verified, so a caller that guards
/// the server delete on this result keeps the server instead of deleting the
/// cache with it.
#[rstest]
#[tokio::test]
async fn detach_volume_rejects_a_read_back_that_still_reports_the_volume(
    backend_fixture: ScalewayBackend,
    handle: InstanceHandle,
) -> Result<()> {
    let (result, requests) = with_stub(
        backend_fixture,
        vec![attached_instance(), patched(), attached_instance()],
        async |backend| backend.detach_volume(&handle, "vol-cache", "proj").await,
    )
    .await?;
    let error = result.expect_err("a still-attached cache must not verify as detached");
    assert!(
        matches!(
            error,
            ScalewayBackendError::VolumeDetachFailed { ref volume_id, ref message, .. }
                if volume_id == "vol-cache" && message.contains("still attached")
        ),
        "{error:?}"
    );
    assert_eq!(requests.len(), 3, "{requests:?}");
    assert!(
        requests
            .get(2)
            .is_some_and(|request| request.starts_with("GET "))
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
        backend.detach_volume(&handle, "vol-cache", "proj").await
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
        backend.detach_volume(&handle, "vol-cache", "proj").await
    })
    .await?;

    let error = result.expect_err("a root entry that cannot be read is not detached");
    broken.assert_rejected(&error);
    assert_eq!(requests.len(), 1, "no PATCH may follow the read");
    assert!(only_request(&requests)?.starts_with("GET "));
    Ok(())
}

/// The detach fixture with one field under `/server` replaced.
fn instance_with_server_field(field: &str, value: serde_json::Value) -> Result<Reply> {
    let mut instance: serde_json::Value =
        serde_json::from_str(include_str!("fixtures/detach-instance.json"))
            .context("detach fixture is not JSON")?;
    *instance
        .pointer_mut(&format!("/server/{field}"))
        .with_context(|| format!("detach fixture has no server field {field}"))? = value;
    Ok(Reply::new(200, serde_json::to_string(&instance)?))
}

/// The fixture with one volume field under `/server/volumes/{index}` replaced.
fn instance_with_volume_field(index: &str, field: &str, value: serde_json::Value) -> Result<Reply> {
    let mut instance: serde_json::Value =
        serde_json::from_str(include_str!("fixtures/detach-instance.json"))
            .context("detach fixture is not JSON")?;
    *instance
        .pointer_mut(&format!("/server/volumes/{index}/{field}"))
        .with_context(|| format!("detach fixture has no volume {index} field {field}"))? = value;
    Ok(Reply::new(200, serde_json::to_string(&instance)?))
}

/// Scenario: the first instance read returns another server or contradicting
/// scope.
///
/// Invariant: the detach is refused before any PATCH, because patching a map
/// read from another server could overwrite the real server's attachments.
#[rstest]
#[case::other_server("id", "other")]
#[case::other_zone("zone", "elsewhere")]
#[case::other_project("project", "other")]
#[tokio::test]
async fn detach_volume_rejects_a_first_read_with_another_identity_or_scope(
    backend_fixture: ScalewayBackend,
    handle: InstanceHandle,
    #[case] field: &str,
    #[case] value: &str,
) -> Result<()> {
    let reply = instance_with_server_field(field, serde_json::json!(value))?;
    let (result, requests) = with_stub(backend_fixture, vec![reply], async |backend| {
        backend.detach_volume(&handle, "vol-cache", "proj").await
    })
    .await?;

    let error = result.expect_err("a mismatched instance read must not be detached");
    assert!(
        matches!(
            error,
            ScalewayBackendError::Provider { ref message }
                if message.contains(value)
        ),
        "{error:?}"
    );
    assert_eq!(requests.len(), 1, "no PATCH may follow: {requests:?}");
    assert!(only_request(&requests)?.starts_with("GET "));
    Ok(())
}

/// Scenario: the read-back after the PATCH returns another server or scope.
///
/// Invariant: the read-back does not prove this server detached its cache, so
/// the operation fails and a caller that guards deletion keeps the server.
#[rstest]
#[case::other_server("id", "other")]
#[case::other_zone("zone", "elsewhere")]
#[case::other_project("project", "other")]
#[tokio::test]
async fn detach_volume_rejects_a_read_back_with_another_identity_or_scope(
    backend_fixture: ScalewayBackend,
    handle: InstanceHandle,
    #[case] field: &str,
    #[case] value: &str,
) -> Result<()> {
    let read_back = instance_with_server_field(field, serde_json::json!(value))?;
    let (result, requests) = with_stub(
        backend_fixture,
        vec![attached_instance(), patched(), read_back],
        async |backend| backend.detach_volume(&handle, "vol-cache", "proj").await,
    )
    .await?;

    let error = result.expect_err("a mismatched read-back must not verify the detach");
    assert!(
        matches!(
            error,
            ScalewayBackendError::VolumeDetachFailed { ref volume_id, ref message, .. }
                if volume_id == "vol-cache" && message.contains(value)
        ),
        "{error:?}"
    );
    assert_eq!(requests.len(), 3, "{requests:?}");
    assert!(
        requests
            .iter()
            .all(|request| !request.starts_with("DELETE ")),
        "a mismatched read-back must not lead to a delete: {requests:?}"
    );
    Ok(())
}

/// Scenario: the read-back carries an attachment whose identifier is empty.
///
/// Invariant: an empty identifier is not proof that the cache is detached, so
/// the read-back is rejected rather than letting the caller delete the server.
#[rstest]
#[tokio::test]
async fn detach_volume_rejects_a_read_back_with_a_blank_attachment_identifier(
    backend_fixture: ScalewayBackend,
    handle: InstanceHandle,
) -> Result<()> {
    let read_back = instance_with_volume_field("1", "id", serde_json::json!(""))?;
    let (result, requests) = with_stub(
        backend_fixture,
        vec![attached_instance(), patched(), read_back],
        async |backend| backend.detach_volume(&handle, "vol-cache", "proj").await,
    )
    .await?;

    let error = result.expect_err("a blank attachment identifier must not verify the detach");
    assert!(
        matches!(
            error,
            ScalewayBackendError::VolumeDetachFailed { ref volume_id, ref message, .. }
                if volume_id == "vol-cache" && message.contains("non-empty identifier")
        ),
        "{error:?}"
    );
    assert_eq!(requests.len(), 3, "{requests:?}");
    Ok(())
}
