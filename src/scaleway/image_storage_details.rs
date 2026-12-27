//! Rendering for an image whose root storage cannot back the requested plan.

use thiserror::Error;

use crate::{
    boot_volume::BootVolumeType,
    scaleway::{ScalewayBackendError, provider_id},
};

/// Details of an image whose root volume cannot back the requested boot disk.
///
/// Kept in its own module so [`crate::ScalewayBackendError`] stays small enough
/// to travel by value; the variant boxes this type.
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
