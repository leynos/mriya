//! Orderly teardown that protects an attached cache volume.
//!
//! Scaleway deletes every volume attached to a server when the server is
//! deleted through the API. Teardown therefore stops the server, detaches the
//! cache, waits until the volume is `available`, and only then deletes the
//! server. If the detach fails, the server is retained: a visible paid server
//! is safer than silently deleting the cache.

use std::time::Instant;

use tokio::time::sleep;

use super::super::{ScalewayBackend, ScalewayBackendError, types::Zone};
use crate::{
    backend::{Backend, InstanceHandle},
    volume::{TeardownFailure, TeardownStage},
};

impl ScalewayBackend {
    /// Stops a running instance before its cache volume is detached.
    ///
    /// Detaching while the guest is running can lose unflushed writes, and the
    /// provider rejects some detach requests from a running server. A server
    /// that has already disappeared counts as stopped.
    ///
    /// # Errors
    ///
    /// Returns a provider error when the power-off action is rejected, and
    /// [`ScalewayBackendError::Timeout`] when the server never reports
    /// `stopped`.
    ///
    /// # Examples
    ///
    /// ```ignore
    /// // The companion instance is running after formatting; this stops it
    /// // before the cache is detached.
    /// backend.power_off_if_needed(&handle).await?;
    /// ```
    pub(in crate::scaleway) async fn power_off_if_needed(
        &self,
        handle: &InstanceHandle,
    ) -> Result<(), ScalewayBackendError> {
        let Some(snapshot) = self.fetch_instance(handle).await? else {
            return Ok(());
        };

        match snapshot.state.as_str() {
            "stopped" => return Ok(()),
            "stopping" => return self.wait_for_stopped(handle).await,
            _ => {
                let zone = Zone::from(handle.zone.as_str());
                self.power_off_instance(&zone, &handle.id).await?;
            }
        }

        self.wait_for_stopped(handle).await
    }

    /// Polls until the instance reports `stopped` or disappears.
    ///
    /// # Errors
    ///
    /// Returns [`ScalewayBackendError::Timeout`] when the deadline elapses
    /// before the server reports `stopped`.
    pub(in crate::scaleway) async fn wait_for_stopped(
        &self,
        handle: &InstanceHandle,
    ) -> Result<(), ScalewayBackendError> {
        let deadline = Instant::now() + self.wait_timeout;
        loop {
            match self.fetch_instance(handle).await? {
                None => return Ok(()),
                Some(snapshot) if snapshot.state.as_str() == "stopped" => return Ok(()),
                Some(_) => {}
            }

            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                break;
            }
            sleep(self.poll_interval.min(remaining)).await;
            if Instant::now() >= deadline {
                break;
            }
        }

        Err(ScalewayBackendError::Timeout {
            action: String::from("wait_for_stopped"),
            instance_id: handle.id.clone(),
        })
    }

    /// Stops the instance when needed, detaches the cache, and destroys it.
    ///
    /// # Errors
    ///
    /// Returns a [`TeardownFailure`] tagged with the stage that failed. A
    /// detach failure carries [`ScalewayBackendError::VolumeDetachRetainsServer`]
    /// and leaves the server intact; a destroy failure means the cache was
    /// already detached. A server is never destroyed while the cache is still
    /// attached.
    ///
    /// # Examples
    ///
    /// ```ignore
    /// // With a cache, the volume is available before the server disappears.
    /// backend.teardown_instance(&handle, Some("vol-cache")).await?;
    ///
    /// // Without a cache the call is a plain destroy.
    /// backend.teardown_instance(&handle, None).await?;
    /// ```
    pub(in crate::scaleway) async fn teardown_instance(
        &self,
        handle: &InstanceHandle,
        volume_id: Option<&str>,
    ) -> Result<(), TeardownFailure<ScalewayBackendError>> {
        if let Some(id) = volume_id {
            self.power_off_if_needed(handle)
                .await
                .map_err(|source| TeardownFailure {
                    stage: TeardownStage::Stopping,
                    source,
                })?;
            if let Err(error) = self.detach_volume(handle, id).await {
                let source = ScalewayBackendError::VolumeDetachRetainsServer {
                    volume_id: id.to_owned(),
                    instance_id: handle.id.clone(),
                    zone: handle.zone.clone(),
                    message: error.to_string(),
                };
                return Err(TeardownFailure {
                    stage: TeardownStage::Detaching,
                    source,
                });
            }
        }

        Backend::destroy(self, handle.clone())
            .await
            .map_err(|source| TeardownFailure {
                stage: TeardownStage::Destroying,
                source,
            })
    }
}
