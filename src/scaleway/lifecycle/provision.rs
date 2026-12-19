//! Orchestrated instance creation with cache preflight and cleanup.
//!
//! A configured cache volume is validated before any server exists: a volume in
//! another zone, another project, the legacy storage class, an attached volume
//! or a volume in a transient status fails without a paid server. After the
//! server POST, the boot volume is verified, the cache is attached, and the
//! instance is powered on. Any failure tears down the server, or retains it
//! when the cache may still be attached.

use super::super::{
    ScalewayBackend,
    ScalewayBackendError,
    backend_impl::PROVIDER_NAME,
    lifecycle::CreatedInstance,
};
use crate::{
    backend::{InstanceHandle, InstanceRequest},
    boot_volume::BootVolumePlan,
};

impl ScalewayBackend {
    /// Creates an instance from an already resolved image identifier and plan.
    ///
    /// This is the seam the loopback tests use: image and plan resolution need
    /// the catalogue, while everything after it is ordinary HTTP.
    ///
    /// # Errors
    ///
    /// Returns a validation error, a preflight volume error, a boot-volume
    /// verification error, the provider's create, attach or power-on error, or
    /// a cleanup error that wraps the original.
    ///
    /// # Examples
    ///
    /// ```ignore
    /// let handle = backend
    ///     .create_with_plan_and_image(&request, "image-1", &plan)
    ///     .await?;
    /// assert_eq!(handle.zone, request.zone);
    /// ```
    pub(in crate::scaleway) async fn create_with_plan_and_image(
        &self,
        request: &InstanceRequest,
        image_id: &str,
        plan: &BootVolumePlan,
    ) -> Result<InstanceHandle, ScalewayBackendError> {
        request.validate()?;
        self.preflight_configured_cache(request).await?;

        let server = self
            .create_instance_stopped_observed(request, image_id, plan)
            .await?;
        let handle = InstanceHandle {
            id: server.id.clone(),
            zone: request.zone.clone(),
            boot_volume: None,
        };
        // User-data is uploaded before the cache is attached, so a failure
        // can delete a server that holds nothing persistent.
        if let Some(user_data) = request.cloud_init_user_data.as_deref() {
            self.apply_user_data_before_boot(&server, &handle, user_data)
                .await?;
        }
        let created = CreatedInstance {
            request,
            server: &server,
            plan,
            handle,
        };

        // A server that exists but cannot be finished is still a resource that
        // will bill. Report the failure as an uncertain allocation so a
        // benchmark records an identifier to look for, then attempt cleanup
        // before returning the original reason.
        match self.finish_created_server(created).await {
            Ok(finished) => Ok(finished),
            Err(failure) => {
                self.notify_lifecycle(
                    &crate::bench::lifecycle::LifecycleEvent::AllocationUncertain {
                        provider: String::from(PROVIDER_NAME),
                        location: failure.handle.zone.clone(),
                        reason: format!(
                            "instance {} was created but could not be finished: {}",
                            failure.handle.id, failure.error
                        ),
                        resource_id: Some(failure.handle.id.clone()),
                    },
                );
                Err(self.clean_up_after_failed_create(failure).await)
            }
        }
    }

    /// Rejects a configured cache volume before any server is created.
    ///
    /// # Errors
    ///
    /// Returns [`ScalewayBackendError::VolumeNotInZone`] for a lookup failure,
    /// [`ScalewayBackendError::VolumeProjectMismatch`],
    /// [`ScalewayBackendError::VolumeLegacy`],
    /// [`ScalewayBackendError::VolumeAlreadyAttached`] or
    /// [`ScalewayBackendError::VolumeUnavailable`] for the other refusals.
    async fn preflight_configured_cache(
        &self,
        request: &InstanceRequest,
    ) -> Result<(), ScalewayBackendError> {
        let Some(volume_id) = request.volume_id.as_deref() else {
            return Ok(());
        };
        let target = PreflightTarget {
            volume_id,
            zone: &request.zone,
            project_id: &request.project_id,
        };
        self.preflight_cache_volume(&target).await
    }

    /// Rejects a configured cache volume before any server is created.
    ///
    /// # Errors
    ///
    /// Returns the refusals described by [`Self::preflight_configured_cache`].
    async fn preflight_cache_volume(
        &self,
        target: &PreflightTarget<'_>,
    ) -> Result<(), ScalewayBackendError> {
        let state = self.get_volume(target.zone, target.volume_id).await?;

        if state.zone != target.zone {
            return Err(ScalewayBackendError::VolumeNotInZone {
                volume_id: target.volume_id.to_owned(),
                zone: target.zone.to_owned(),
            });
        }
        // A blank project ID is outside the documented response, so it must not
        // bypass the ownership check.
        if state.project_id.trim() != target.project_id.trim() {
            return Err(ScalewayBackendError::VolumeProjectMismatch {
                volume_id: target.volume_id.to_owned(),
                expected_project_id: target.project_id.to_owned(),
                actual_project_id: state.project_id.clone(),
            });
        }
        if state.is_legacy() {
            return Err(ScalewayBackendError::VolumeLegacy {
                volume_id: target.volume_id.to_owned(),
            });
        }
        check_size(&state, target)?;
        check_attached(&state, target)?;
        if !state.status.is_available() {
            return Err(ScalewayBackendError::VolumeUnavailable {
                volume_id: target.volume_id.to_owned(),
                status: state.status.to_string(),
                guidance: String::from("wait until it is 'available' before using it as a cache"),
            });
        }
        Ok(())
    }

    /// Rejects a cache volume that is the instance's root volume.
    ///
    /// IDs are compared after trimming whitespace. Attaching the root volume
    /// again as the cache volume would corrupt the volume map, so the request
    /// fails with `VolumeAttachmentFailed` instead.
    ///
    /// # Examples
    ///
    /// ```ignore
    /// // Padding around the identifier is ignored when comparing.
    /// let err =
    ///     ScalewayBackend::validate_cache_volume_id(" vol-1 ", "vol-1", &handle).unwrap_err();
    /// assert!(matches!(err, ScalewayBackendError::VolumeAttachmentFailed { .. }));
    ///
    /// // Two different volumes pass, so the attachment may proceed.
    /// ScalewayBackend::validate_cache_volume_id("vol-cache", "vol-1", &handle)?;
    /// ```
    pub(in crate::scaleway) fn validate_cache_volume_id(
        cache_volume_id: &str,
        root_volume_id: &str,
        handle: &InstanceHandle,
    ) -> Result<(), ScalewayBackendError> {
        if cache_volume_id.trim() == root_volume_id.trim() {
            return Err(ScalewayBackendError::VolumeAttachmentFailed {
                volume_id: cache_volume_id.trim().to_owned(),
                instance_id: handle.id.clone(),
                // No request was made: the identifier was refused locally.
                status: 0,
                message: String::from("refuse to attach root volume as cache volume"),
            });
        }

        Ok(())
    }
}

/// Cache volume and the location it must match before any server exists.
struct PreflightTarget<'a> {
    /// Configured volume identifier.
    volume_id: &'a str,
    /// Availability Zone the volume must belong to.
    zone: &'a str,
    /// Project the volume must belong to.
    project_id: &'a str,
}

/// Rejects an existing volume whose size is outside the supported range.
///
/// The contract for an existing cache is the provider-wide Block Storage range
/// in whole decimal gigabytes, not the creation request's defaults: an
/// imported volume is judged on the bytes the provider reports.
fn check_size(
    state: &crate::volume::VolumeState,
    target: &PreflightTarget<'_>,
) -> Result<(), ScalewayBackendError> {
    let minimum_bytes =
        crate::volume::MIN_VOLUME_SIZE_GB.saturating_mul(crate::volume::BYTES_PER_GB);
    let maximum_bytes =
        crate::volume::MAX_VOLUME_SIZE_GB.saturating_mul(crate::volume::BYTES_PER_GB);
    let clamped = state.size_bytes.clamp(minimum_bytes, maximum_bytes);
    let aligned = state.size_bytes.is_multiple_of(crate::volume::BYTES_PER_GB);
    if clamped != state.size_bytes || !aligned {
        return Err(ScalewayBackendError::VolumeSizeUnsupported {
            volume_id: target.volume_id.to_owned(),
            size_bytes: state.size_bytes,
            guidance: format!(
                "the contract is {minimum_bytes}..={maximum_bytes} bytes in whole decimal gigabytes; resize or replace the volume"
            ),
        });
    }
    Ok(())
}

/// Rejects a volume that is attached or carries any reference.
fn check_attached(
    state: &crate::volume::VolumeState,
    target: &PreflightTarget<'_>,
) -> Result<(), ScalewayBackendError> {
    let Some(references) = state.references.as_deref() else {
        return Err(ScalewayBackendError::VolumeAttachmentUnknown {
            volume_id: target.volume_id.to_owned(),
        });
    };
    if !state.status.is_in_use() && references.is_empty() {
        return Ok(());
    }
    let described = if references.is_empty() {
        String::from("provider reports status in_use")
    } else {
        references
            .iter()
            .map(crate::volume::VolumeReference::describe)
            .collect::<Vec<_>>()
            .join(", ")
    };
    Err(ScalewayBackendError::VolumeAlreadyAttached {
        volume_id: target.volume_id.to_owned(),
        references: described,
        recovery: detach_hint(references, target),
    })
}

/// Builds a runnable command, or a lookup instruction, for the attachment.
fn detach_hint(
    references: &[crate::volume::VolumeReference],
    target: &PreflightTarget<'_>,
) -> String {
    let lookup = || {
        format!(
            "find the attaching resource with `scw block volume get {} zone={}`",
            target.volume_id, target.zone
        )
    };
    // Only an instance server can be asked to detach; use the first server
    // reference that actually carries an ID, since an earlier blank one
    // cannot name a command.
    if let Some(reference) = references
        .iter()
        .filter(|reference| reference.resource_type.contains("server"))
        .find(|reference| !reference.resource_id.trim().is_empty())
    {
        return format!(
            "detach it with `scw instance server detach-volume server-id={} volume-id={} zone={}`",
            reference.resource_id, target.volume_id, target.zone
        );
    }
    lookup()
}

#[cfg(test)]
mod hint_tests {
    //! Unit tests for the attachment recovery hint.

    use super::{PreflightTarget, detach_hint};
    use crate::volume::VolumeReference;

    /// Builds one reference.
    fn reference(resource_type: &str, resource_id: &str) -> VolumeReference {
        VolumeReference {
            id: String::from("ref"),
            resource_type: String::from(resource_type),
            resource_id: String::from(resource_id),
            status: String::from("attached"),
        }
    }

    /// The target used by every case.
    fn target() -> PreflightTarget<'static> {
        PreflightTarget {
            volume_id: "vol-1",
            zone: "fr-par-1",
            project_id: "project",
        }
    }

    #[test]
    fn a_missing_server_id_falls_back_to_the_lookup() {
        let hint = detach_hint(&[reference("instance_server", "")], &target());
        assert!(hint.contains("scw block volume get vol-1"), "{hint}");
        assert!(!hint.contains("detach-volume"), "{hint}");
    }

    #[test]
    fn a_non_server_reference_also_falls_back_to_the_lookup() {
        let hint = detach_hint(&[reference("unknown_resource", "res-1")], &target());
        assert!(hint.contains("scw block volume get vol-1"), "{hint}");
    }

    #[test]
    fn the_first_usable_server_reference_names_the_command() {
        let hint = detach_hint(
            &[
                reference("instance_server", ""),
                reference("instance_server", "srv-1"),
            ],
            &target(),
        );
        assert!(
            hint.contains("detach-volume server-id=srv-1 volume-id=vol-1"),
            "{hint}"
        );
    }

    #[test]
    fn a_mixed_list_prefers_the_server_reference() {
        let hint = detach_hint(
            &[
                reference("unknown_resource", "res-1"),
                reference("instance_server", "srv-2"),
            ],
            &target(),
        );
        assert!(hint.contains("server-id=srv-2"), "{hint}");
    }
}
