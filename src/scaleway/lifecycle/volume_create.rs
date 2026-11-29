//! Block Storage volume creation helpers for the Scaleway backend.

use serde::{Deserialize, Serialize};

use super::super::{ScalewayBackend, ScalewayBackendError};
use crate::volume::{VolumeHandle, VolumeRequest};

/// Volume type requested for cache volumes (Scaleway Block Storage SSD).
const VOLUME_TYPE_BLOCK: &str = "b_ssd";

/// JSON body for the create-volume call.
///
/// # Examples
///
/// ```ignore
/// // Untagged and organisation-less volumes omit those keys entirely.
/// let body = CreateVolumeRequest {
///     name: String::from("mriya-cache"),
///     size: 20_000_000_000,
///     volume_type: String::from(VOLUME_TYPE_BLOCK),
///     project: String::from("proj-1"),
///     organization: None,
///     tags: Vec::new(),
/// };
/// let json = serde_json::to_value(&body)?;
/// assert_eq!(json["volume_type"], "b_ssd");
/// assert!(json.get("organization").is_none());
/// assert!(json.get("tags").is_none());
/// ```
#[derive(Serialize)]
struct CreateVolumeRequest {
    /// Volume name as supplied by the caller.
    name: String,
    /// Volume size in bytes, taken from `VolumeRequest::size_bytes`.
    size: u64,
    /// Provider volume type; always `VOLUME_TYPE_BLOCK` here.
    volume_type: String,
    /// Project that will own the volume.
    project: String,
    /// Optional organization identifier, omitted from the body when unset.
    #[serde(skip_serializing_if = "Option::is_none")]
    organization: Option<String>,
    /// Tags for identifying cache volumes; omitted from the body when empty.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    tags: Vec<String>,
}

/// Wrapper for the volume object returned by a successful create call.
///
/// # Examples
///
/// ```ignore
/// // The provider nests the volume under `volume`. Both `id` and `zone` are
/// // required, so both must be present for this to deserialize.
/// let response: CreateVolumeResponse = serde_json::from_str(
///     r#"{"volume":{"id":"vol-1","zone":"fr-par-1"}}"#,
/// )?;
/// assert_eq!(response.volume.id, "vol-1");
/// assert_eq!(response.volume.zone, "fr-par-1");
/// ```
#[derive(Deserialize)]
struct CreateVolumeResponse {
    /// The created volume as reported by the provider.
    volume: ScalewayVolume,
}

/// The subset of the provider's volume object that mriya reads.
///
/// # Examples
///
/// ```ignore
/// // Unknown provider fields are ignored; the identifier and zone are kept.
/// let volume: ScalewayVolume = serde_json::from_str(
///     r#"{"id":"vol-1","zone":"fr-par-1","extra":"ignored"}"#,
/// )?;
/// assert_eq!(volume.id, "vol-1");
/// assert_eq!(volume.zone, "fr-par-1");
/// ```
#[derive(Deserialize)]
struct ScalewayVolume {
    /// Provider identifier of the volume.
    id: String,
    /// Zone in which the provider placed the volume.
    zone: String,
}

impl ScalewayBackend {
    /// Creates a new Block Storage volume.
    ///
    /// # Errors
    ///
    /// Returns [`ScalewayBackendError::VolumeCreateFailed`] when the provider
    /// rejects the creation request. A request that fails before producing a
    /// response, or whose response body cannot be parsed, returns
    /// [`ScalewayBackendError::Provider`] instead.
    ///
    /// # Examples
    ///
    /// ```ignore
    /// // A successful create returns the provider's identifier for the volume.
    /// let handle = backend.create_volume(&request).await?;
    /// assert_eq!(handle.id, "vol-1");
    ///
    /// // A rejected create names the volume and the provider's message.
    /// let err = backend.create_volume(&request).await.unwrap_err();
    /// assert!(matches!(err, ScalewayBackendError::VolumeCreateFailed { .. }));
    /// ```
    /// Reports that a volume create may have allocated a resource whose
    /// identifier could not be learned.
    ///
    /// The request reached the provider before the failure, so a volume can
    /// exist even though its response could not be read.
    fn note_uncertain_volume(&self, request: &VolumeRequest) {
        self.notify_lifecycle(
            &crate::bench::lifecycle::LifecycleEvent::AllocationUncertain {
                provider: String::from(super::super::backend_impl::PROVIDER_NAME),
                location: request.zone.clone(),
                reason: format!(
                    "the create response for volume {:?} could not be read",
                    request.name
                ),
                resource_id: None,
            },
        );
    }

    /// Creates a Block Storage volume and returns its handle.
    ///
    /// # Errors
    ///
    /// Returns a provider error when the create request fails, or a
    /// [`ScalewayBackendError::Provider`] error when a successful response
    /// cannot be read or parsed. The lifecycle event emitted for an
    /// unreadable successful response reports the allocation as uncertain,
    /// because the volume may exist without an identifier here.
    pub(in crate::scaleway) async fn create_volume(
        &self,
        request: &VolumeRequest,
    ) -> Result<VolumeHandle, ScalewayBackendError> {
        let url = format!("{}/zones/{}/volumes", self.instance_api_base, request.zone);
        let payload = CreateVolumeRequest {
            name: request.name.clone(),
            size: request.size_bytes,
            volume_type: String::from(VOLUME_TYPE_BLOCK),
            project: request.project_id.clone(),
            organization: request.organisation_id.clone(),
            tags: Self::volume_tags(self.test_run_id.as_deref()),
        };

        let response = super::HTTP_CLIENT
            .post(&url)
            .header("X-Auth-Token", &self.config.secret_key)
            .json(&payload)
            .timeout(super::HTTP_TIMEOUT)
            .send()
            .await
            .map_err(|err| ScalewayBackendError::Provider {
                message: err.to_string(),
            })?;

        let status = response.status();
        let body = match response.bytes().await {
            Ok(body) => body,
            Err(err) => {
                self.note_uncertain_volume(request);
                return Err(ScalewayBackendError::Provider {
                    message: err.to_string(),
                });
            }
        };

        if status.is_success() {
            let parsed: CreateVolumeResponse = match serde_json::from_slice(&body) {
                Ok(parsed) => parsed,
                Err(err) => {
                    self.note_uncertain_volume(request);
                    return Err(ScalewayBackendError::Provider {
                        message: err.to_string(),
                    });
                }
            };
            let handle = VolumeHandle {
                id: parsed.volume.id,
                zone: parsed.volume.zone,
            };
            // A volume is a billed resource like any other, so the benchmark
            // sink must hear about it; otherwise a retained cache volume is
            // invisible to a campaign's residual record.
            self.notify_lifecycle(&crate::bench::lifecycle::LifecycleEvent::ResourceCreated {
                provider: String::from(super::super::backend_impl::PROVIDER_NAME),
                resource_id: handle.id.clone(),
                location: request.zone.clone(),
                product: String::from("block-storage"),
            });
            return Ok(handle);
        }

        let message = String::from_utf8_lossy(&body).into_owned();
        Err(ScalewayBackendError::VolumeCreateFailed {
            name: request.name.clone(),
            zone: request.zone.clone(),
            message,
        })
    }
}
