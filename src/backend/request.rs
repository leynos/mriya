//! The instance request and its builder.
//!
//! This module defines `InstanceRequest`, the validated parameters for
//! creating one disposable instance, and its builder. The request carries the
//! image, instance type, zone, project and optional cache volume, boot volume,
//! cloud-init, run identifier and expiry that every backend and manifest
//! consumes.

use super::BackendError;
use crate::{boot_volume::BootVolumeRequest, cloud_init};

/// Parameters required to create a new instance.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct InstanceRequest {
    /// Human readable label used for the boot image. The backend resolves this
    /// to a provider specific image identifier.
    pub image_label: String,
    /// Commercial type or flavour to request (for example `DEV1-S`).
    pub instance_type: String,
    /// Target availability zone (for example `fr-par-1`).
    pub zone: String,
    /// Project identifier used for billing and ownership.
    pub project_id: String,
    /// Optional organization identifier used only to filter the project-scoped
    /// image lookup.
    ///
    /// Create requests never send it: the Instances API accepts precisely one
    /// of `project` and `organization`, and rejects a body containing both.
    /// The project identifier alone selects the scope for created instances.
    pub organisation_id: Option<String>,
    /// CPU architecture requested for the instance.
    pub architecture: String,
    /// Optional volume ID to attach for persistent storage.
    ///
    /// This is the retained cache volume. It is never the boot volume: the
    /// boot disk is described by [`InstanceRequest::boot_volume`].
    pub volume_id: Option<String>,
    /// Boot-storage settings for the instance's root volume.
    ///
    /// Unset settings follow the backend's documented compatibility default,
    /// which the resolved [`BootVolumePlan`](crate::boot_volume::BootVolumePlan) records.
    pub boot_volume: BootVolumeRequest,
    /// Optional cloud-init user-data payload (cloud-config YAML or script).
    ///
    /// When provided, the backend passes the blob through to the provider so
    /// cloud-init can provision packages and other system configuration before
    /// the remote command begins.
    pub cloud_init_user_data: Option<String>,
    /// Identifier reported in the run manifest and applied as a provider tag.
    ///
    /// The tag lets an operator find an instance that outlived the local
    /// process, so the identifier is generated before provisioning rather than
    /// after a handle exists.
    pub run_id: Option<String>,
    /// Unix timestamp at which this process stops the run.
    ///
    /// This is the local deadline recorded unchanged in the manifest and
    /// enforced by the command gate. The provider's `mriya-expires-<seconds>`
    /// tag is derived from it with a fixed ten-minute (600 second) grace
    /// period added by the backend, so a sweep becomes eligible ten minutes
    /// after the local deadline; the tag lets the sweep act without the local
    /// manifest or process.
    pub expires_at_unix_seconds: Option<u64>,
}

impl InstanceRequest {
    /// Starts a builder for an [`InstanceRequest`].
    #[must_use]
    pub fn builder() -> InstanceRequestBuilder { InstanceRequestBuilder::new() }

    /// Validates the request, returning a descriptive error when a required
    /// field is missing.
    ///
    /// The required fields are checked in a fixed order, so a request with
    /// several problems reports the first one by name rather than an
    /// arbitrary one. For example, an empty image label and an empty zone
    /// report `image_label`.
    ///
    /// # Errors
    ///
    /// Returns [`BackendError::Validation`] when any required string field is
    /// empty or the cloud-init payload is not valid user-data, and
    /// [`BackendError::InvalidValue`] when a supplied expiry is zero.
    pub fn validate(&self) -> Result<(), BackendError> {
        let required = [
            ("image_label", self.image_label.as_str()),
            ("instance_type", self.instance_type.as_str()),
            ("zone", self.zone.as_str()),
            ("project_id", self.project_id.as_str()),
            ("architecture", self.architecture.as_str()),
        ];
        for (field, value) in required {
            if value.is_empty() {
                return Err(BackendError::Validation(field.to_owned()));
            }
        }
        self.validate_optional_fields()
    }

    /// Validates the settings that are allowed to be absent.
    ///
    /// # Errors
    ///
    /// Returns [`BackendError::Validation`] when a supplied boot size is zero
    /// or the cloud-init payload is not valid user-data, and
    /// [`BackendError::InvalidValue`] when a supplied expiry is zero.
    fn validate_optional_fields(&self) -> Result<(), BackendError> {
        self.boot_volume
            .validate()
            .map_err(|_| BackendError::Validation(String::from("boot_volume_size_gb")))?;
        if let Some(payload) = self.cloud_init_user_data.as_deref()
            && cloud_init::validate_payload(payload).is_err()
        {
            return Err(BackendError::Validation(String::from(
                "cloud_init_user_data",
            )));
        }
        if self
            .run_id
            .as_deref()
            .is_some_and(|value| value.trim().is_empty())
        {
            return Err(BackendError::Validation(String::from("run_id")));
        }
        if self.expires_at_unix_seconds == Some(0) {
            // `None` is valid: not every request declares a lifetime. A
            // supplied zero is a value failure, not a missing field.
            return Err(BackendError::InvalidValue(String::from(
                "expires_at_unix_seconds must be non-zero when supplied",
            )));
        }
        Ok(())
    }

    /// Returns the run identifier with surrounding whitespace removed.
    ///
    /// The provider's `mriya-run-<id>` tag trims the identifier, so every
    /// consumer that records it must apply the same rule or the manifest and
    /// the tag can disagree.
    #[must_use]
    pub fn canonical_run_id(&self) -> Option<String> {
        self.run_id.as_deref().map(str::trim).map(str::to_owned)
    }
}

/// Builder for [`InstanceRequest`] that defers trimming and validation to
/// construction.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct InstanceRequestBuilder {
    /// Image label; trimmed on build.
    image_label: String,
    /// Instance type; trimmed on build.
    instance_type: String,
    /// Availability zone; trimmed on build.
    zone: String,
    /// Project identifier; trimmed on build.
    project_id: String,
    /// Optional organization identifier, used only for image lookup; trimmed
    /// on build when present.
    organisation_id: Option<String>,
    /// CPU architecture; trimmed on build.
    architecture: String,
    /// Optional cache volume ID; trimmed on build when present.
    volume_id: Option<String>,
    /// Boot-storage settings; carried through unchanged.
    boot_volume: BootVolumeRequest,
    /// Optional cloud-init payload; kept verbatim, with no trimming.
    cloud_init_user_data: Option<String>,
    /// Optional run identifier; trimmed on build.
    run_id: Option<String>,
    /// Optional local deadline; the backend derives the sweep tag from it.
    expires_at_unix_seconds: Option<u64>,
}

impl InstanceRequestBuilder {
    /// Creates an empty builder; fields must be populated before build.
    #[must_use]
    pub fn new() -> Self { Self::default() }

    /// Sets the image label.
    #[must_use]
    pub fn image_label(mut self, value: impl Into<String>) -> Self {
        self.image_label = value.into();
        self
    }

    /// Sets the instance type.
    #[must_use]
    pub fn instance_type(mut self, value: impl Into<String>) -> Self {
        self.instance_type = value.into();
        self
    }

    /// Sets the availability zone.
    #[must_use]
    pub fn zone(mut self, value: impl Into<String>) -> Self {
        self.zone = value.into();
        self
    }

    /// Sets the project identifier.
    #[must_use]
    pub fn project_id(mut self, value: impl Into<String>) -> Self {
        self.project_id = value.into();
        self
    }

    /// Sets the optional organization identifier, which filters the
    /// project-scoped image lookup and is never sent in a create request.
    #[must_use]
    pub fn organisation_id(mut self, value: Option<String>) -> Self {
        self.organisation_id = value;
        self
    }

    /// Sets the architecture.
    #[must_use]
    pub fn architecture(mut self, value: impl Into<String>) -> Self {
        self.architecture = value.into();
        self
    }

    /// Sets the optional volume ID for persistent storage.
    #[must_use]
    pub fn volume_id(mut self, value: Option<String>) -> Self {
        self.volume_id = value;
        self
    }

    /// Sets the boot-storage settings for the instance's root volume.
    ///
    /// For example, a builder given a 20 GB local request sends that plan,
    /// while one given [`BootVolumeRequest::default`] accepts the backend's
    /// compatibility default.
    #[must_use]
    pub const fn boot_volume(mut self, value: BootVolumeRequest) -> Self {
        self.boot_volume = value;
        self
    }

    /// Sets optional cloud-init user-data content.
    #[must_use]
    pub fn cloud_init_user_data(mut self, value: Option<String>) -> Self {
        self.cloud_init_user_data = value;
        self
    }

    /// Sets the optional run identifier recorded in the manifest and tag.
    #[must_use]
    pub fn run_id(mut self, value: Option<String>) -> Self {
        self.run_id = value;
        self
    }

    /// Sets the Unix timestamp at which the local run stops.
    ///
    /// The backend adds its fixed ten-minute (600 second) grace period when it
    /// writes the provider's expiry tag, so the sweep does not race the
    /// process's own teardown.
    #[must_use]
    pub const fn expires_at_unix_seconds(mut self, value: Option<u64>) -> Self {
        self.expires_at_unix_seconds = value;
        self
    }

    /// Builds and validates the [`InstanceRequest`], trimming string inputs.
    ///
    /// # Errors
    ///
    /// Returns [`BackendError::Validation`] when any required field is empty.
    pub fn build(self) -> Result<InstanceRequest, BackendError> {
        let request = InstanceRequest {
            image_label: self.image_label.trim().to_owned(),
            instance_type: self.instance_type.trim().to_owned(),
            zone: self.zone.trim().to_owned(),
            project_id: self.project_id.trim().to_owned(),
            organisation_id: self.organisation_id.map(|value| value.trim().to_owned()),
            architecture: self.architecture.trim().to_owned(),
            volume_id: self.volume_id.map(|value| value.trim().to_owned()),
            boot_volume: self.boot_volume,
            cloud_init_user_data: self.cloud_init_user_data,
            run_id: self.run_id.map(|value| value.trim().to_owned()),
            expires_at_unix_seconds: self.expires_at_unix_seconds,
        };
        request.validate()?;
        Ok(request)
    }
}

#[cfg(test)]
mod tests {
    //! Request validation and run-identifier normalization.

    use super::InstanceRequestBuilder;
    use crate::backend::BackendError;

    /// A builder with every required field populated.
    fn builder() -> InstanceRequestBuilder {
        InstanceRequestBuilder::new()
            .image_label("ubuntu")
            .instance_type("DEV1-S")
            .zone("fr-par-1")
            .project_id("project")
            .architecture("x86_64")
    }

    #[test]
    fn a_blank_run_id_is_rejected() {
        let result = builder().run_id(Some(String::from("   "))).build();

        assert!(
            matches!(&result, Err(BackendError::Validation(field)) if field.as_str() == "run_id"),
            "{result:?}"
        );
    }

    #[test]
    fn a_padded_run_id_is_trimmed_on_build_and_canonicalized() {
        let request = builder()
            .run_id(Some(String::from("  run-7  ")))
            .build()
            .expect("the request should validate");

        assert_eq!(request.run_id.as_deref(), Some("run-7"));
        assert_eq!(request.canonical_run_id().as_deref(), Some("run-7"));
    }

    #[test]
    fn an_absent_run_id_is_allowed() {
        let request = builder().build().expect("the request should validate");

        assert_eq!(request.run_id, None);
        assert_eq!(request.canonical_run_id(), None);
    }

    #[test]
    fn a_zero_expiry_is_rejected_as_an_invalid_value() {
        let result = builder().expires_at_unix_seconds(Some(0)).build();

        assert!(
            matches!(&result, Err(BackendError::InvalidValue(field)) if field.contains("expires_at_unix_seconds")),
            "{result:?}"
        );
    }

    #[test]
    fn an_absent_expiry_is_allowed() {
        let request = builder().build().expect("the request should validate");

        assert_eq!(request.expires_at_unix_seconds, None);
    }

    #[test]
    fn a_non_zero_expiry_is_accepted() {
        let request = builder()
            .expires_at_unix_seconds(Some(1_700_000_000))
            .build()
            .expect("the request should validate");

        assert_eq!(request.expires_at_unix_seconds, Some(1_700_000_000));
    }
}
