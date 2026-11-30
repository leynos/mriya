//! Detail types rendered at the adapter edge.

use scaleway_rs::ScalewayError;
use thiserror::Error;

use super::ScalewayBackendError;
use crate::{
    backend::BackendError,
    boot_volume::{BootVolumeMismatch, BootVolumeType},
    config::ConfigError,
    provisioning::format_size,
    scaleway::provider_id,
};

/// Details of an image whose root volume cannot back a boot volume.
///
/// Kept separate from the error enum so the enum stays small enough to travel
/// by value; see `ScalewayBackendError::ImageStorageIncompatible`.
#[derive(Clone, Debug, Eq, PartialEq, Error)]
#[error(
    "image '{label}' (arch {arch}) in zone {zone} has root volume type \
     '{observed}', which cannot back {requested}",
    requested = requested.map_or_else(
        || String::from("any boot volume"),
        |kind| format!("a {} boot volume", provider_id(kind)),
    )
)]
pub struct ImageStorageIncompatibleDetails {
    /// Image label passed by the caller.
    pub label: String,
    /// Architecture requested by the caller.
    pub arch: String,
    /// Zone used for the lookup.
    pub zone: String,
    /// Distinct root-volume types the candidate images reported.
    pub observed: String,
    /// Storage type the profile asked for, if any.
    pub requested: Option<BootVolumeType>,
}

impl From<ImageStorageIncompatibleDetails> for ScalewayBackendError {
    fn from(value: ImageStorageIncompatibleDetails) -> Self {
        Self::ImageStorageIncompatible(Box::new(value))
    }
}

/// Provider-facing mismatch text, built at the adapter edge.
///
/// The domain carries the structured type and size; this type renders them
/// with the provider's identifiers and the report's units.
#[derive(Clone, Debug, Eq, Error, PartialEq)]
pub enum BootVolumeMismatchDetails {
    /// The instance reported no bootable root volume.
    #[error("instance {instance_id} reported no bootable root volume")]
    Missing {
        /// Instance whose root volume was missing.
        instance_id: String,
    },
    /// The reported type or size differs from the plan.
    #[error(
        "instance {instance_id} root volume {volume_id} is {actual}, but the plan \
         requested {expected}"
    )]
    Differs {
        /// Instance holding the root volume.
        instance_id: String,
        /// Provider identifier of the root volume.
        volume_id: String,
        /// What the plan asked for, rendered for an operator.
        expected: String,
        /// What the provider reported, rendered for an operator.
        actual: String,
    },
}

impl From<BootVolumeMismatch> for ScalewayBackendError {
    fn from(value: BootVolumeMismatch) -> Self {
        let details = match value {
            BootVolumeMismatch::Missing { instance_id } => {
                BootVolumeMismatchDetails::Missing { instance_id }
            }
            BootVolumeMismatch::Differs {
                instance_id,
                volume_id,
                expected_type,
                expected_size_bytes,
                actual_type,
                actual_size_bytes,
            } => BootVolumeMismatchDetails::Differs {
                instance_id,
                volume_id,
                expected: format!(
                    "{} {}",
                    provider_id(expected_type),
                    format_size(expected_size_bytes)
                ),
                actual: format!(
                    "{} {}",
                    provider_id(actual_type),
                    format_size(actual_size_bytes)
                ),
            },
        };
        Self::BootVolumeMismatch(Box::new(details))
    }
}

impl From<ScalewayError> for ScalewayBackendError {
    fn from(value: ScalewayError) -> Self {
        Self::Provider {
            message: value.to_string(),
        }
    }
}

impl From<BackendError> for ScalewayBackendError {
    fn from(value: BackendError) -> Self {
        match &value {
            BackendError::Validation(field) => Self::Validation(field.clone()),
            BackendError::VolumeIdNotUuid { .. } => Self::Validation(value.to_string()),
        }
    }
}

impl From<ConfigError> for ScalewayBackendError {
    fn from(value: ConfigError) -> Self { Self::Config(value.to_string()) }
}

impl ScalewayBackendError {
    /// Reports whether a failure may have left the cache volume attached.
    ///
    /// A rollback that failed before a detach was confirmed retains the
    /// server, so deleting the volume could destroy data that is still in use.
    #[must_use]
    pub const fn cache_may_be_attached(&self) -> bool {
        matches!(
            self,
            Self::RollbackFailed {
                cache_may_be_attached: true,
                ..
            } | Self::VolumeAttachmentUnverified { .. }
                | Self::CreateCleanupFailed { .. }
                | Self::VolumeDetachRetainsServer { .. }
        )
    }
}
