//! Provider lifecycle operations for the live three-VM cache flow.
//!
//! These helpers create and provision the billed resources used by the live
//! flow and confirm that ordered teardown leaves the cache volume available.

use anyhow::{Context, Result};
use mriya::{
    AccessReadiness,
    Backend,
    InstanceHandle,
    InstanceNetworking,
    Syncer,
    VolumeBackend,
    VolumeHandle,
    VolumeRequest,
    VolumeStatus,
    sync::ProcessCommandRunner,
};

use crate::harness::{CacheHarness, VOLUME_SIZE_BYTES};

/// Creates a dedicated volume and waits until it is available.
pub(super) async fn create_volume(harness: &CacheHarness) -> Result<VolumeHandle> {
    let name = format!("mriya-cache-{}", uuid::Uuid::new_v4().simple());
    let request = VolumeRequest::new(
        name,
        VOLUME_SIZE_BYTES,
        harness.config.default_zone.clone(),
        harness.config.default_project_id.clone(),
    );
    let volume = harness
        .backend
        .create_volume(&request)
        .await
        .context("create cache volume")?;
    if let Err(error) = harness
        .backend
        .wait_for_volume_status(&volume.zone, &volume.id, VolumeStatus::Available)
        .await
    {
        return match harness.backend.delete_volume(&volume).await {
            Ok(()) => Err(error).context("wait for volume availability"),
            Err(cleanup) => Err(anyhow::anyhow!(
                "waiting for volume {} failed: {error}; deleting it also failed: {cleanup}",
                volume.id
            )),
        };
    }
    Ok(volume)
}

/// Creates a server with the cache attached and waits for authenticated SSH.
///
/// The TCP wait and the authenticated probe share one bootstrap budget, so a
/// guest that installs the configured key after the port opens is still given
/// the remaining time. A failed readiness step goes through ordered teardown.
pub(super) async fn provision(
    harness: &CacheHarness,
    syncer: &Syncer<ProcessCommandRunner>,
    volume: &VolumeHandle,
) -> Result<(InstanceHandle, InstanceNetworking)> {
    let mut request = harness.config.as_request().context("build request")?;
    request.volume_id = Some(volume.id.clone());
    request.cloud_init_user_data = None;

    let handle = harness
        .backend
        .create(&request)
        .await
        .context("create instance with cache")?;
    let readiness = AccessReadiness::default();
    let started = std::time::Instant::now();
    let budget = readiness.budget();
    let ready = match tokio::time::timeout(budget, harness.backend.wait_for_ready(&handle)).await {
        Ok(Ok(networking)) => syncer
            .wait_for_authenticated_ssh(&networking, readiness.remaining_after(started.elapsed()))
            .await
            .map(|()| networking)
            .map_err(anyhow::Error::new),
        Ok(Err(error)) => Err(error.into()),
        Err(_) => Err(anyhow::anyhow!(
            "the shared bootstrap budget of {budget:?} expired before the instance became TCP-ready"
        )),
    };
    match ready {
        Ok(networking) => Ok((handle, networking)),
        Err(error) => {
            if let Err(teardown) = harness.backend.teardown(&handle, Some(&volume.id)).await {
                return Err(anyhow::anyhow!(
                    "readiness failed ({error}) and teardown failed ({teardown}); server {} retained",
                    handle.id
                ));
            }
            Err(error).context("wait for instance readiness")
        }
    }
}

/// Tears the VM down, then confirms the volume is available.
pub(super) async fn teardown_and_check(
    harness: &CacheHarness,
    handle: InstanceHandle,
    volume: &VolumeHandle,
) -> Result<String> {
    harness
        .backend
        .teardown(&handle, Some(&volume.id))
        .await
        .with_context(|| format!("ordered teardown for server {}", handle.id))?;
    let state = harness
        .backend
        .get_volume(&volume.zone, &volume.id)
        .await
        .context("read volume after teardown")?;
    if state.status != VolumeStatus::Available {
        anyhow::bail!(
            "volume {} should be available after teardown, got {}",
            volume.id,
            state.status
        );
    }
    Ok(state.status.to_string())
}
