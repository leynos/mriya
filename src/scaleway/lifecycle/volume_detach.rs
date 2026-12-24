//! Block Storage volume detachment helpers for the Scaleway backend.

use std::collections::HashMap;

use super::{
    super::{
        ScalewayBackend,
        ScalewayBackendError,
        volume::{UpdateInstanceVolumesRequest, VolumeAttachment},
    },
    create::CreatedVolume,
    volume_attach::VolumePatchContext,
};
use crate::backend::InstanceHandle;

impl ScalewayBackend {
    /// Detaches a volume from the instance while preserving the root volume.
    ///
    /// The instance is re-read first so the replacement payload keeps whatever
    /// the provider currently reports at index `"0"`. Reading through the
    /// backend's own HTTP boundary, rather than the SDK helper, lets callers
    /// substitute a loopback API.
    ///
    /// After the PATCH the instance is read again and the returned attachment
    /// map must prove `volume_id` is no longer attached. A caller that deletes
    /// the server after this returns therefore knows the volume is not only
    /// absent from the request it sent, but absent from the provider's state.
    ///
    /// # Errors
    ///
    /// Returns [`ScalewayBackendError::VolumeNotFound`] when the instance
    /// reports no root volume at index `"0"`,
    /// [`ScalewayBackendError::BootVolumeInvalid`] when index `"0"` cannot be
    /// decoded, and [`ScalewayBackendError::VolumeDetachFailed`] when the API
    /// rejects the detachment request or the read-back still reports the
    /// volume attached or omits its attachment map. A request that fails before
    /// producing a response, such as a connection error, returns
    /// [`ScalewayBackendError::Provider`] instead, so a caller must not assume
    /// every failure carries the detach variant.
    ///
    /// # Examples
    ///
    /// ```ignore
    /// // The instance read is preserved; a rejected PATCH reports both ids.
    /// let err = backend.detach_volume(&handle, "vol-cache").await.unwrap_err();
    /// assert!(matches!(err, ScalewayBackendError::VolumeDetachFailed { .. }));
    ///
    /// // An instance reporting no volume at index "0" is rejected up front.
    /// let err = backend.detach_volume(&handle, "vol-cache").await.unwrap_err();
    /// assert!(matches!(err, ScalewayBackendError::VolumeNotFound { .. }));
    ///
    /// // A malformed index "0" is reported as a decode failure, not as absence.
    /// let err = backend.detach_volume(&handle, "vol-cache").await.unwrap_err();
    /// assert!(matches!(err, ScalewayBackendError::BootVolumeInvalid { .. }));
    /// ```
    pub(in crate::scaleway) async fn detach_volume(
        &self,
        handle: &InstanceHandle,
        volume_id: &str,
    ) -> Result<(), ScalewayBackendError> {
        let instance = self.get_instance(handle).await?;

        let Some(raw) = instance
            .volumes
            .as_ref()
            .and_then(|volumes| volumes.get("0"))
        else {
            return Err(ScalewayBackendError::VolumeNotFound {
                volume_id: String::from("0"),
                zone: handle.zone.clone(),
            });
        };
        let volume = serde_json::from_value::<CreatedVolume>(raw.clone()).map_err(|error| {
            ScalewayBackendError::BootVolumeInvalid {
                message: format!(
                    "instance {} volume 0 in zone {} could not be decoded: {error}",
                    handle.id, handle.zone
                ),
            }
        })?;
        let volume_type = volume
            .volume_type
            .as_deref()
            .and_then(|value| crate::scaleway::parse_volume_type(value).ok());
        let root = (volume.id, volume_type);

        let mut volumes = HashMap::new();
        volumes.insert(
            String::from("0"),
            VolumeAttachment::boot_root(root.0, root.1),
        );

        let request = UpdateInstanceVolumesRequest { volumes };
        self.patch_instance_volumes(handle, &request, VolumePatchContext::detach(volume_id))
            .await?;
        self.verify_volume_detached(handle, volume_id).await
    }

    /// Re-reads the instance and confirms the detach PATCH removed `volume_id`.
    async fn verify_volume_detached(
        &self,
        handle: &InstanceHandle,
        volume_id: &str,
    ) -> Result<(), ScalewayBackendError> {
        let refreshed = self.get_instance(handle).await?;
        let Some(volumes) = refreshed.volumes.as_ref() else {
            return Err(detach_verification_failure(
                handle,
                volume_id,
                "the instance read after the detach update omitted its attachment map",
            ));
        };
        for raw in volumes.values() {
            let Some(attached_id) = raw.get("id").and_then(serde_json::Value::as_str) else {
                return Err(detach_verification_failure(
                    handle,
                    volume_id,
                    "the instance read after the detach update carried an attachment \
                     without an identifier",
                ));
            };
            if attached_id == volume_id {
                return Err(detach_verification_failure(
                    handle,
                    volume_id,
                    "the volume is still attached after the detach update",
                ));
            }
        }
        Ok(())
    }
}

/// Builds the failure reported when a detach read-back cannot prove the volume
/// is gone.
fn detach_verification_failure(
    handle: &InstanceHandle,
    volume_id: &str,
    message: &str,
) -> ScalewayBackendError {
    ScalewayBackendError::VolumeDetachFailed {
        volume_id: volume_id.to_owned(),
        instance_id: handle.id.clone(),
        status: 0,
        message: String::from(message),
    }
}
