//! Provider-facing text for a root volume that differs from the plan.
//!
//! The domain carries the structured type and size; this type renders them with
//! the provider's identifiers and the report's units, and is boxed inside the
//! backend error so the enum stays small enough to travel by value.

use thiserror::Error;

use crate::{
    boot_volume::BootVolumeMismatch,
    provisioning::format_size,
    scaleway::{ScalewayBackendError, provider_id},
};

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
