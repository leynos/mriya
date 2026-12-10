//! Detail types rendered at the adapter edge.

use scaleway_rs::ScalewayError;
use thiserror::Error;

use super::ScalewayBackendError;
use crate::{
    backend::BackendError,
    boot_volume::BootVolumeType,
    config::ConfigError,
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
    /// A cleanup failure is judged by the cause it wraps: a refused or never
    /// sent attachment proves nothing was attached, even though the server
    /// cleanup then failed.
    ///
    /// # Returns
    ///
    /// `true` when the failure leaves attachment or detachment unconfirmed, so
    /// the cache may still be attached. `false` when the failure proves the
    /// attachment never happened, which keeps volume deletion safe.
    #[must_use]
    pub const fn cache_may_be_attached(&self) -> bool {
        match self {
            Self::RollbackFailed {
                cache_may_be_attached: true,
                ..
            }
            | Self::VolumeAttachmentUnverified { .. }
            | Self::VolumeDetachRetainsServer { .. } => true,
            // A cleanup failure retains the server. Only a cause that proves
            // the cache was never attached keeps deletion safe; every other
            // cause leaves the attachment or the detach unconfirmed.
            Self::CreateCleanupFailed { source, .. } => !source.proven_not_attached(),
            _ => false,
        }
    }

    /// Reports whether this error proves the cache was never attached.
    ///
    /// The wrapped cause is inspected so a cleanup failure keeps the original
    /// decision. Status 0 means no request was sent, and a 4xx proves the
    /// request did not apply; any other status may have attached the volume.
    const fn proven_not_attached(&self) -> bool {
        match self {
            Self::VolumeAttachmentFailed {
                status: 0 | 400..=499,
                ..
            } => true,
            Self::CreateCleanupFailed { source, .. } => source.proven_not_attached(),
            _ => false,
        }
    }
}
