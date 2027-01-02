//! The submitted-request section of the run manifest.
//!
//! Kept beside the manifest rather than inside it: the manifest is the
//! document schema, while this section mirrors the request the caller built,
//! including the provider values the request resolved before provisioning.

use serde::{Deserialize, Serialize};

use crate::{backend::InstanceRequest, boot_volume::BootVolumeType};

/// The instance request as it was submitted.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RequestRecord {
    /// Image label the caller requested.
    pub image_label: String,
    /// Commercial instance type the caller requested.
    pub instance_type: String,
    /// Availability zone the caller requested.
    pub zone: String,
    /// CPU architecture the caller requested.
    pub architecture: String,
    /// Retained cache volume the caller attached, when any.
    pub cache_volume_id: Option<String>,
    /// Boot-volume type the caller requested, as the provider names it.
    pub boot_volume_type: Option<String>,
    /// Boot-volume capacity the caller requested, in decimal gigabytes.
    pub boot_volume_size_gb: Option<u32>,
    /// Whether the request carried cloud-init user-data.
    pub cloud_init_requested: bool,
    /// Run identifier used for provider tagging.
    pub run_id: Option<String>,
    /// Local Unix deadline at which the process stops the run.
    ///
    /// This is recorded unchanged from the request. The provider's sweep tag
    /// is derived from it with a ten-minute (600 second) grace period, so
    /// Scaleway sweeps the instance only after that grace has also elapsed.
    pub expires_at_unix_seconds: Option<u64>,
}

impl RequestRecord {
    /// Builds the submitted-request section from an instance request.
    ///
    /// Cache configuration and the cloud-init digest are added later by the
    /// recorder, which has the sync configuration that describes them.
    ///
    /// # Examples
    ///
    /// ```
    /// use mriya::{InstanceRequest, provenance::RequestRecord};
    ///
    /// let request = InstanceRequest::builder()
    ///     .image_label("ubuntu")
    ///     .instance_type("DEV1-S")
    ///     .zone("fr-par-1")
    ///     .project_id("project")
    ///     .architecture("x86_64")
    ///     .build()?;
    /// let record = RequestRecord::from_request(&request, |kind| kind.label().to_owned());
    /// assert_eq!(record.instance_type, "DEV1-S");
    /// # Ok::<(), mriya::backend::BackendError>(())
    /// ```
    #[must_use]
    pub fn from_request(
        request: &InstanceRequest,
        volume_type_name: impl Fn(BootVolumeType) -> String,
    ) -> Self {
        Self {
            image_label: request.image_label.clone(),
            instance_type: request.instance_type.clone(),
            zone: request.zone.clone(),
            architecture: request.architecture.clone(),
            cache_volume_id: request.volume_id.clone(),
            boot_volume_type: request.boot_volume.volume_type.map(volume_type_name),
            boot_volume_size_gb: request.boot_volume.size_gb,
            cloud_init_requested: request.cloud_init_user_data.is_some(),
            run_id: request.canonical_run_id(),
            expires_at_unix_seconds: request.expires_at_unix_seconds,
        }
    }
}
