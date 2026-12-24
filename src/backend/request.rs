//! Instance request parameters, validation and builder.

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
    /// which the resolved [`crate::boot_volume::BootVolumePlan`] records.
    pub boot_volume: BootVolumeRequest,
    /// Optional cloud-init user-data payload (cloud-config YAML or script).
    ///
    /// When provided, the backend passes the blob through to the provider so
    /// cloud-init can provision packages and other system configuration before
    /// the remote command begins.
    pub cloud_init_user_data: Option<String>,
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
    /// Returns [`BackendError::Validation`] when a required string field is
    /// empty, when the boot size is zero, or when `cloud_init_user_data` is
    /// not valid, and [`BackendError::VolumeIdNotUuid`] when `volume_id` is
    /// present but is not a canonical hyphenated UUID. Match the UUID variant
    /// when the distinction matters to the caller; both are rejected before
    /// any provider request.
    ///
    /// # Examples
    ///
    /// ```
    /// use mriya::InstanceRequest;
    ///
    /// let request = InstanceRequest::builder()
    ///     .image_label("ubuntu")
    ///     .instance_type("DEV1-S")
    ///     .zone("fr-par-1")
    ///     .project_id("project")
    ///     .architecture("x86_64")
    ///     .volume_id(Some(String::from("not-a-uuid")))
    ///     .build();
    /// assert!(request.is_err());
    /// ```
    pub fn validate(&self) -> Result<(), BackendError> {
        if let Some(field) = self.first_missing_field() {
            return Err(BackendError::Validation(field.to_owned()));
        }
        if let Some(volume_id) = self.volume_id.as_deref()
            && !is_canonical_uuid(volume_id)
        {
            return Err(BackendError::VolumeIdNotUuid {
                value: volume_id.to_owned(),
            });
        }
        self.validate_optional_fields()
    }

    /// Validates the settings that are allowed to be absent.
    ///
    /// # Errors
    ///
    /// Returns [`BackendError::Validation`] when a supplied boot size is zero,
    /// or when a supplied cloud-init payload is not valid user-data.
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
        Ok(())
    }

    /// Returns the first required string field that is empty, if any.
    ///
    /// # Returns
    ///
    /// The field name used in [`BackendError::Validation`], or `None` when all
    /// required fields are present.
    fn first_missing_field(&self) -> Option<&'static str> {
        [
            ("image_label", self.image_label.as_str()),
            ("instance_type", self.instance_type.as_str()),
            ("zone", self.zone.as_str()),
            ("project_id", self.project_id.as_str()),
            ("architecture", self.architecture.as_str()),
        ]
        .into_iter()
        .find(|(_, value)| value.is_empty())
        .map(|(field, _)| field)
    }
}

/// Reports whether `value` is a canonical hyphenated UUID.
///
/// Block Storage identifiers are UUIDs, and the value is later interpolated
/// into a guest shell command, so the shape is checked before it travels.
///
/// # Examples
///
/// ```
/// use mriya::backend::is_canonical_uuid;
///
/// assert!(is_canonical_uuid("11111111-2222-3333-4444-555555555555"));
/// assert!(!is_canonical_uuid("11111111222233334444555555555555"));
/// assert!(!is_canonical_uuid(
///     "11111111-2222-3333-4444-55555555555; rm -rf /"
/// ));
/// ```
#[must_use]
pub fn is_canonical_uuid(value: &str) -> bool {
    !value.is_empty()
        && value.len() == 36
        && value
            .chars()
            .enumerate()
            .all(|(index, character)| match index {
                8 | 13 | 18 | 23 => character == '-',
                _ => character.is_ascii_hexdigit(),
            })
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
        };
        request.validate()?;
        Ok(request)
    }
}

#[cfg(test)]
mod property_tests {
    //! Property tests for canonical UUID validation.
    //!
    //! A canonical value is the hyphenated 8-4-4-4-12 form. The accepted
    //! generator supplies a witness for every position class, so a check that
    //! rejected every value could not pass.

    use proptest::prelude::*;

    use super::is_canonical_uuid;

    /// Builds the canonical form from thirty-two hexadecimal digits.
    fn canonical(digits: &[u8; 32]) -> String {
        let mut hex = String::with_capacity(36);
        let mut remaining = digits
            .iter()
            .map(|byte| char::from_digit(u32::from(byte & 0x0f), 16).unwrap_or('0'));
        for (group, length) in [8, 4, 4, 4, 12].into_iter().enumerate() {
            if group > 0 {
                hex.push('-');
            }
            for digit in remaining.by_ref().take(length) {
                hex.push(digit);
            }
        }
        hex
    }

    proptest! {
        #[test]
        fn any_canonical_form_is_accepted(digits in any::<[u8; 32]>()) {
            prop_assert!(is_canonical_uuid(&canonical(&digits)));
        }

        #[test]
        fn a_wrong_separator_position_is_rejected(digits in any::<[u8; 32]>()) {
            let mut value = canonical(&digits);
            // Move the first hyphen one position later.
            value.replace_range(7..9, "-0");
            prop_assert!(!is_canonical_uuid(&value), "{}", value);
        }

        #[test]
        fn a_value_of_another_length_is_rejected(value in ".{0,40}") {
            prop_assume!(value.len() != 36);
            prop_assert!(!is_canonical_uuid(&value), "{}", value);
        }
    }
}
