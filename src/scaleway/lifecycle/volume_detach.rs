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
    /// # Errors
    ///
    /// Returns [`ScalewayBackendError::VolumeNotFound`] when the instance
    /// reports no root volume or index `"0"` is malformed, and
    /// [`ScalewayBackendError::VolumeDetachFailed`] when the API rejects the
    /// detachment request. A request that fails before producing a response,
    /// such as a connection error, returns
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
    /// ```
    pub(in crate::scaleway) async fn detach_volume(
        &self,
        handle: &InstanceHandle,
        volume_id: &str,
    ) -> Result<(), ScalewayBackendError> {
        let instance = self.get_instance(handle).await?;

        let root = instance
            .volumes
            .as_ref()
            .and_then(|volumes| volumes.get("0"))
            .and_then(|raw| serde_json::from_value::<CreatedVolume>(raw.clone()).ok())
            .map(|volume| {
                let volume_type = volume
                    .volume_type
                    .as_deref()
                    .and_then(|value| crate::scaleway::parse_volume_type(value).ok());
                (volume.id, volume_type)
            })
            .ok_or_else(|| ScalewayBackendError::VolumeNotFound {
                volume_id: String::from("0"),
                zone: handle.zone.clone(),
            })?;

        let mut volumes = HashMap::new();
        volumes.insert(
            String::from("0"),
            VolumeAttachment::boot_root(root.0, root.1),
        );

        let request = UpdateInstanceVolumesRequest { volumes };
        self.patch_instance_volumes(handle, &request, VolumePatchContext::detach(volume_id))
            .await
    }
}
