//! Block Storage volume attachment helpers for the Scaleway backend.

use std::collections::HashMap;

use reqwest::Method;

use super::{
    super::{
        ScalewayBackend,
        ScalewayBackendError,
        volume::{UpdateInstanceVolumesRequest, VolumeAttachment},
    },
    http::{ProviderFailure, ResponseError, checked_response},
};
use crate::backend::InstanceHandle;

/// Direction of a volume PATCH, used to choose the matching error variant.
///
/// The action-specific variants describe only a *non-success HTTP response*.
/// A request that never produced a response, such as a connection failure or
/// an elapsed timeout, yields `ScalewayBackendError::Provider` instead, because
/// there is no status for the action to describe. See
/// `patch_instance_volumes` for the exact mapping.
#[derive(Copy, Clone, Debug)]
pub(super) enum VolumePatchAction {
    /// The PATCH adds a volume; a rejected response maps to
    /// `VolumeAttachmentFailed`.
    Attach,
    /// The PATCH removes a volume; a rejected response maps to
    /// `VolumeDetachFailed`.
    Detach,
}

impl VolumePatchAction {
    /// Builds the error variant matching this action from the failure details.
    ///
    /// Retains the volume and instance identifiers so the reported failure
    /// names both without the caller having to reconstruct them, and carries
    /// the provider's response body, or its unreadable-body detail, as
    /// `message`.
    ///
    /// # Examples
    ///
    /// ```ignore
    /// let err = VolumePatchAction::Attach.into_error(
    ///     String::from("vol-1"),
    ///     String::from("srv-1"),
    ///     String::from("{\"message\":\"conflict\"}"),
    /// );
    /// assert!(matches!(err, ScalewayBackendError::VolumeAttachmentFailed { .. }));
    ///
    /// // The same details map to the detach variant for the other direction.
    /// let err = VolumePatchAction::Detach.into_error(
    ///     String::from("vol-1"),
    ///     String::from("srv-1"),
    ///     String::from("{\"message\":\"conflict\"}"),
    /// );
    /// assert!(matches!(err, ScalewayBackendError::VolumeDetachFailed { .. }));
    /// ```
    fn into_error(self, rejection: PatchRejection) -> ScalewayBackendError {
        match self {
            Self::Attach => ScalewayBackendError::VolumeAttachmentFailed {
                volume_id: rejection.volume_id,
                instance_id: rejection.instance_id,
                status: rejection.status,
                message: rejection.message,
            },
            Self::Detach => ScalewayBackendError::VolumeDetachFailed {
                volume_id: rejection.volume_id,
                instance_id: rejection.instance_id,
                status: rejection.status,
                message: rejection.message,
            },
        }
    }

    /// Builds the action-specific error from a shared provider failure.
    fn provider_failure_error(
        self,
        volume_id: String,
        instance_id: String,
        failure: &ProviderFailure,
    ) -> ScalewayBackendError {
        self.into_error(PatchRejection {
            volume_id,
            instance_id,
            status: failure.status,
            message: failure.body_message(),
        })
    }
}

/// The provider's rejection of a volume PATCH, grouped so the mapping to an
/// error stays a short call.
#[derive(Clone, Debug)]
pub(super) struct PatchRejection {
    /// Volume the PATCH named.
    pub(super) volume_id: String,
    /// Instance the PATCH targeted.
    pub(super) instance_id: String,
    /// HTTP status the provider returned.
    pub(super) status: u16,
    /// Response body, carried through as the message.
    pub(super) message: String,
}

/// Identifies the volume and direction of a PATCH so a failure can be
/// reported as an attach or detach error.
///
/// # Examples
///
/// ```ignore
/// // The context records which direction the PATCH takes.
/// let attach = VolumePatchContext::attach("vol-1");
/// assert_eq!(attach.action, VolumePatchAction::Attach);
/// let detach = VolumePatchContext::detach("vol-1");
/// assert_eq!(detach.action, VolumePatchAction::Detach);
/// ```
#[derive(Copy, Clone, Debug)]
pub(super) struct VolumePatchContext<'a> {
    /// Identifier of the volume being attached or detached.
    volume_id: &'a str,
    /// Whether the PATCH attaches or detaches the volume.
    action: VolumePatchAction,
}

impl<'a> VolumePatchContext<'a> {
    /// Context for attaching `volume_id`.
    pub(super) const fn attach(volume_id: &'a str) -> Self {
        Self {
            volume_id,
            action: VolumePatchAction::Attach,
        }
    }

    /// Context for detaching `volume_id`.
    pub(super) const fn detach(volume_id: &'a str) -> Self {
        Self {
            volume_id,
            action: VolumePatchAction::Detach,
        }
    }
}

impl ScalewayBackend {
    /// Attaches a volume to a stopped instance.
    ///
    /// The volume must be in the same zone as the instance. The attachment
    /// uses the shared lifecycle HTTP boundary so the configured base, timeout
    /// and provider error detail apply here too.
    ///
    /// # Errors
    ///
    /// Returns [`ScalewayBackendError::VolumeAttachmentFailed`] when the API
    /// rejects the attachment request. A request that fails before producing a
    /// response, such as a connection error, returns
    /// [`ScalewayBackendError::Provider`] instead, so a caller must not assume
    /// every failure carries the attachment variant. Returns
    /// [`ScalewayBackendError::VolumeNotFound`] only when `root_volume_id` is
    /// blank; that check runs before any request is made.
    ///
    /// A non-blank root volume identifier is always sent, so the literal
    /// `"0"` is *not* rejected here. Volume indices and volume identifiers are
    /// different things: `"0"` is the map key the PATCH uses, and a provider
    /// identifier incidentally equal to `"0"` would be forwarded unchanged.
    ///
    /// # Examples
    ///
    /// ```ignore
    /// // A blank root volume is rejected before any request is sent.
    /// let err = backend
    ///     .attach_volume(&handle, "vol-1", String::from("  "))
    ///     .await
    ///     .unwrap_err();
    /// assert!(matches!(err, ScalewayBackendError::VolumeNotFound { .. }));
    ///
    /// // A well-formed root volume PATCHes index "0" and "1" onto the instance.
    /// backend.attach_volume(&handle, "vol-1", String::from("root-1")).await?;
    /// ```
    pub(in crate::scaleway) async fn attach_volume(
        &self,
        handle: &InstanceHandle,
        volume_id: &str,
        root: &crate::boot_volume::RootVolume,
    ) -> Result<(), ScalewayBackendError> {
        if root.id.trim().is_empty() {
            return Err(ScalewayBackendError::VolumeNotFound {
                volume_id: String::from("0"),
                zone: handle.zone.clone(),
            });
        }

        let mut volumes = HashMap::new();

        // Preserve the root volume at index "0". The provider requires the
        // volume type on this entry when the root is Block Storage, and
        // rejects it for local storage, so the root's own type decides.
        volumes.insert(
            String::from("0"),
            VolumeAttachment::boot_root(root.id.clone(), Some(root.volume_type)),
        );

        // Add the cache volume at index "1". A server accepts only volumes
        // from its own storage family, so the root's type also names the
        // cache's: an SBS server must declare `sbs_volume` on this entry, and
        // a local server must omit it.
        let cache_family = match root.volume_type {
            crate::boot_volume::BootVolumeType::Sbs => crate::ownership::StorageFamily::Block,
            crate::boot_volume::BootVolumeType::Local => crate::ownership::StorageFamily::Instance,
        };
        volumes.insert(
            String::from("1"),
            VolumeAttachment::new(volume_id.to_owned(), false, cache_family),
        );

        let request = UpdateInstanceVolumesRequest { volumes };
        self.patch_instance_volumes(handle, &request, VolumePatchContext::attach(volume_id))
            .await
    }

    /// Sends a PATCH request to update instance volumes.
    ///
    /// # Errors
    ///
    /// A request that fails to send, such as a connection error or an elapsed
    /// timeout, returns [`ScalewayBackendError::Provider`]. Only a response
    /// with a non-success status reaches `VolumePatchAction::into_error`, which
    /// is why the action-specific variants describe rejected responses and not
    /// every PATCH failure.
    ///
    /// # Examples
    ///
    /// ```ignore
    /// let context = VolumePatchContext::attach("vol-1");
    /// // A 2xx response resolves to `Ok`.
    /// backend.patch_instance_volumes(&handle, &request, context).await?;
    ///
    /// // A rejected response carries the provider body in the error message.
    /// let err = backend.patch_instance_volumes(&handle, &request, context).await.unwrap_err();
    /// assert!(matches!(err, ScalewayBackendError::VolumeAttachmentFailed { .. }));
    /// ```
    pub(super) async fn patch_instance_volumes(
        &self,
        handle: &InstanceHandle,
        request: &UpdateInstanceVolumesRequest,
        context: VolumePatchContext<'_>,
    ) -> Result<(), ScalewayBackendError> {
        let url = self.instance_url(&format!("/zones/{}/servers/{}", handle.zone, handle.id));

        match checked_response(self.request(Method::PATCH, &url).json(request)).await {
            Ok(_) => Ok(()),
            Err(ResponseError::Transport(detail)) => Err(ScalewayBackendError::Provider {
                message: format!("Request: {detail}"),
            }),
            Err(ResponseError::Status(failure)) => Err(context.action.provider_failure_error(
                context.volume_id.to_owned(),
                handle.id.clone(),
                &failure,
            )),
        }
    }
}
