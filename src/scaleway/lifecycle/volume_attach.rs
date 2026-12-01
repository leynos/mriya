//! Volume attachment through the dedicated Instances endpoint.
//!
//! The request names one volume and its provider type, so the provider keeps
//! the rest of the server's volume map. After the response is parsed, the
//! returned map is checked against the map from create time: the root entry and
//! every unrelated entry must survive, and the cache entry must be present with
//! `volume_type: sbs_volume`. Creation then waits for the Block Storage status
//! `in_use` so the caller never assumes a successful attach too early.

use super::{
    super::{
        ScalewayBackend,
        ScalewayBackendError,
        volume::{
            AttachServerVolumeRequest,
            ExpectedVolumeMap,
            ServerVolumesResponse,
            verify_attached,
        },
    },
    boot_capture::expected_map,
};
use crate::{backend::InstanceHandle, volume::VolumeStatus};

/// Classifies a failed attachment from its HTTP status.
///
/// A 4xx rejection proves the request never took effect. Any other status may
/// have attached the volume, so it must stay detachable and the caller retains
/// the server.
struct AttachmentFailure;

impl AttachmentFailure {
    /// Builds the error that matches `status`.
    fn from_status(
        handle: &InstanceHandle,
        volume_id: &str,
        status: reqwest::StatusCode,
        message: String,
    ) -> ScalewayBackendError {
        if status.is_client_error() {
            ScalewayBackendError::VolumeAttachmentFailed {
                volume_id: volume_id.to_owned(),
                instance_id: handle.id.clone(),
                status: status.as_u16(),
                message,
            }
        } else {
            ScalewayBackendError::VolumeAttachmentUnverified {
                volume_id: volume_id.to_owned(),
                instance_id: handle.id.clone(),
                message,
            }
        }
    }
}

impl ScalewayBackend {
    /// Attaches a volume to the server's current volume map.
    ///
    /// The map is read from the instance immediately before the attachment,
    /// so an entry added since create time is preserved and verified too.
    ///
    /// # Errors
    ///
    /// Returns the instance lookup error, or the same failures as
    /// [`ScalewayBackend::attach_volume`].
    pub(in crate::scaleway) async fn attach_volume_to_current_map(
        &self,
        handle: &InstanceHandle,
        volume_id: &str,
    ) -> Result<(), ScalewayBackendError> {
        let instance = self.get_instance(handle).await?;
        // Without a baseline the attachment map can only be checked for the
        // cache itself, so a lost or replaced root volume would go unnoticed.
        let expected = expected_map(&instance).map_err(|message| {
            ScalewayBackendError::VolumeAttachmentFailed {
                volume_id: volume_id.to_owned(),
                instance_id: handle.id.clone(),
                status: 0,
                message,
            }
        })?;
        // The response check compares against this map, so it must contain the
        // real root at index "0": a boot-flagged entry elsewhere, or a target
        // already occupying the root index, would leave root survival
        // unverified.
        let has_root = expected
            .get("0")
            .is_some_and(|entry| !entry.id.trim().is_empty() && entry.id != volume_id);
        if !has_root {
            return Err(ScalewayBackendError::VolumeAttachmentFailed {
                volume_id: volume_id.to_owned(),
                instance_id: handle.id.clone(),
                status: 0,
                message: concat!(
                    "the instance report did not identify a root volume at index 0, ",
                    "so the root could not be recorded before attachment"
                )
                .to_owned(),
            });
        }
        self.attach_volume(handle, volume_id, &expected).await
    }

    /// Attaches a volume to a stopped instance and waits for `in_use`.
    ///
    /// # Errors
    ///
    /// Returns [`ScalewayBackendError::VolumeAttachmentFailed`] only for a 4xx
    /// rejection, which proves nothing was attached. Any other non-success
    /// status, an unparsable body or a map that violates the contract means the
    /// volume may be attached, so those return
    /// [`ScalewayBackendError::VolumeAttachmentUnverified`] and the caller must
    /// detach before destroying the server. Lookup and timeout errors from the
    /// status wait propagate unchanged.
    ///
    /// # Examples
    ///
    /// ```ignore
    /// let expected = expected_map(&server);
    /// backend.attach_volume(&handle, "vol-cache", &expected).await?;
    /// ```
    pub(in crate::scaleway) async fn attach_volume(
        &self,
        handle: &InstanceHandle,
        volume_id: &str,
        expected: &ExpectedVolumeMap,
    ) -> Result<(), ScalewayBackendError> {
        let url = format!(
            "{}/zones/{}/servers/{}/attach-volume",
            self.instance_api_base, handle.zone, handle.id
        );
        let payload = AttachServerVolumeRequest::new(volume_id);

        let response = super::http::send_raw(
            super::HTTP_CLIENT
                .post(&url)
                .header("X-Auth-Token", &self.config.secret_key)
                .json(&payload),
        )
        .await?;

        let status = response.status();
        // The status decides the classification, so it is captured before the
        // body: losing the body of a definitive 4xx must not turn a refusal
        // into an uncertain attachment that retains the server.
        let body = match response.text().await {
            Ok(body) => body,
            Err(err) => {
                return Err(AttachmentFailure::from_status(
                    handle,
                    volume_id,
                    status,
                    format!("attach-volume returned {status}; body unreadable: {err}"),
                ));
            }
        };

        if !status.is_success() {
            // A refusal carries the provider's own body; an uncertain failure
            // also names the status so the retention reason is visible.
            let message = if status.is_client_error() {
                body
            } else {
                format!("attach-volume returned {status}: {body}")
            };
            return Err(AttachmentFailure::from_status(
                handle, volume_id, status, message,
            ));
        }

        let parsed: ServerVolumesResponse = serde_json::from_str(&body).map_err(|err| {
            ScalewayBackendError::VolumeAttachmentUnverified {
                volume_id: volume_id.to_owned(),
                instance_id: handle.id.clone(),
                message: format!("attach-volume response was not a server object: {err}"),
            }
        })?;
        verify_attached(&parsed.server.volumes, volume_id, expected).map_err(|message| {
            ScalewayBackendError::VolumeAttachmentUnverified {
                volume_id: volume_id.to_owned(),
                instance_id: handle.id.clone(),
                message,
            }
        })?;

        self.wait_for_volume_status(&handle.zone, volume_id, VolumeStatus::InUse)
            .await?;
        Ok(())
    }
}
