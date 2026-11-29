//! The subset of the provider's image payload that selection reads.
//!
//! The provider's image object is much larger, and an unfamiliar field must
//! not fail a lookup, so only these fields are modelled.

use serde::Deserialize;

/// One image as the provider's list endpoint reports it.
///
/// Only the fields selection reads are modelled. The provider's image payload
/// is much larger, and an unfamiliar field must not fail a lookup.
#[derive(Clone, Debug, Deserialize)]
pub(in crate::scaleway) struct Image {
    /// Provider identifier of the image.
    pub(in crate::scaleway) id: String,
    /// Architecture the image targets.
    #[serde(default)]
    pub(in crate::scaleway) arch: String,
    /// Provider lifecycle state; only `available` is selectable.
    #[serde(default)]
    pub(in crate::scaleway) state: String,
    /// Creation timestamp, used to pick the newest candidate.
    #[serde(default)]
    pub(in crate::scaleway) creation_date: String,
    /// The image's own root volume.
    pub(in crate::scaleway) root_volume: ImageRootVolume,
}

/// The root volume facts an image reports.
#[derive(Clone, Debug, Deserialize)]
pub(in crate::scaleway) struct ImageRootVolume {
    /// Root capacity in bytes.
    pub(in crate::scaleway) size: u64,
    /// Provider identifier of the root storage type.
    #[serde(default)]
    pub(in crate::scaleway) volume_type: String,
}

/// One page of the image list.
#[derive(Debug, Deserialize)]
pub(in crate::scaleway) struct ImageListResponse {
    /// Images on this page; an empty list marks the end of pagination.
    pub(in crate::scaleway) images: Vec<Image>,
}
