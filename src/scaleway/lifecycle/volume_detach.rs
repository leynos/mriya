//! Block Storage volume detachment helpers for the Scaleway backend.

use std::collections::HashMap;

use super::{
    super::{
        ScalewayBackend,
        ScalewayBackendError,
        volume::{UpdateInstanceVolumesRequest, VolumeAttachment},
    },
    create::{CreatedServer, CreatedVolume},
    volume_attach::VolumePatchContext,
};
use crate::backend::InstanceHandle;

impl ScalewayBackend {
    /// Detaches a volume from the instance while preserving the root volume.
    ///
    /// The instance is re-read first so the replacement payload keeps whatever
    /// the provider currently reports at index `"0"`. Reading through the
    /// shared lifecycle HTTP boundary lets callers substitute a loopback API
    /// and apply the common timeout and error detail. Both reads must return
    /// the server named by `handle` within `project_id`; a different identity
    /// or contradicting scope is rejected before the PATCH or before the detach
    /// is accepted.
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
    /// decoded or has a blank identifier, and
    /// [`ScalewayBackendError::VolumeDetachFailed`] when the API rejects the
    /// detachment request, the read-back reports another identity or scope,
    /// still reports the volume attached, omits its attachment map, or carries
    /// an attachment with a blank identifier. A request that fails before
    /// producing a response, such as a connection error, returns
    /// [`ScalewayBackendError::Provider`] instead, so a caller must not assume
    /// every failure carries the detach variant. An identity or scope
    /// contradiction on the first read is also [`ScalewayBackendError::Provider`].
    ///
    /// # Examples
    ///
    /// ```ignore
    /// // The instance read is preserved; a rejected PATCH reports both ids.
    /// let err = backend
    ///     .detach_volume(&handle, "vol-cache", "proj")
    ///     .await
    ///     .unwrap_err();
    /// assert!(matches!(err, ScalewayBackendError::VolumeDetachFailed { .. }));
    ///
    /// // An instance reporting no volume at index "0" is rejected up front.
    /// let err = backend
    ///     .detach_volume(&handle, "vol-cache", "proj")
    ///     .await
    ///     .unwrap_err();
    /// assert!(matches!(err, ScalewayBackendError::VolumeNotFound { .. }));
    ///
    /// // A malformed index "0" is reported as a decode failure, not as absence.
    /// let err = backend
    ///     .detach_volume(&handle, "vol-cache", "proj")
    ///     .await
    ///     .unwrap_err();
    /// assert!(matches!(err, ScalewayBackendError::BootVolumeInvalid { .. }));
    /// ```
    pub(in crate::scaleway) async fn detach_volume(
        &self,
        handle: &InstanceHandle,
        volume_id: &str,
        project_id: &str,
    ) -> Result<(), ScalewayBackendError> {
        let instance = self.get_instance(handle).await?;
        if let Some(message) = detach_identity_problem(&instance, handle, project_id) {
            return Err(ScalewayBackendError::Provider { message });
        }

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
        if volume.id.trim().is_empty() {
            return Err(ScalewayBackendError::BootVolumeInvalid {
                message: format!(
                    "instance {} volume 0 in zone {} has a blank identifier",
                    handle.id, handle.zone
                ),
            });
        }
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
        self.verify_volume_detached(handle, volume_id, project_id)
            .await
    }

    /// Re-reads the instance and confirms the detach PATCH removed `volume_id`.
    async fn verify_volume_detached(
        &self,
        handle: &InstanceHandle,
        volume_id: &str,
        project_id: &str,
    ) -> Result<(), ScalewayBackendError> {
        let refreshed = self.get_instance(handle).await?;
        if let Some(message) = detach_identity_problem(&refreshed, handle, project_id) {
            return Err(detach_verification_failure(handle, volume_id, &message));
        }
        let Some(volumes) = refreshed.volumes.as_ref() else {
            return Err(detach_verification_failure(
                handle,
                volume_id,
                "the instance read after the detach update omitted its attachment map",
            ));
        };
        for raw in volumes.values() {
            let Some(attached_id) = raw
                .get("id")
                .and_then(serde_json::Value::as_str)
                .filter(|id| !id.trim().is_empty())
            else {
                return Err(detach_verification_failure(
                    handle,
                    volume_id,
                    "the instance read after the detach update carried an attachment \
                     without a non-empty identifier",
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

/// Returns why an instance read cannot be trusted for this detach, if any.
///
/// A zone- and project-scoped GET that returns another server would let the
/// PATCH target the wrong host or let a read-back from that host count as
/// proof that this server detached its cache. An omitted zone or project is
/// accepted because the request URL and project parameter already scope it.
fn detach_identity_problem(
    instance: &CreatedServer,
    handle: &InstanceHandle,
    project_id: &str,
) -> Option<String> {
    if instance.id != handle.id {
        return Some(format!(
            "instance read returned {}, but {} was requested",
            instance.id, handle.id
        ));
    }
    if !instance.is_in_zone(&handle.zone) {
        return Some(format!(
            "instance {} was reported in zone {}, but {} was requested",
            instance.id, instance.zone, handle.zone
        ));
    }
    if !instance.is_in_project(project_id) {
        return Some(format!(
            "instance {} was reported in project {}, but {} was requested",
            instance.id, instance.project, project_id
        ));
    }
    None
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
