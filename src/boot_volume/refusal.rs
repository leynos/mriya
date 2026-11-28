//! Why the provider-neutral boot-volume resolver refused a request.
//!
//! The refusal names the rule and the facts it read, but not the commercial
//! type or the image identifier: a backend adapter adds those when it maps the
//! refusal into its own error, so the domain stays free of provider wording.

use super::{BootVolumeType, types::BootVolumeError};

/// Why resolution refused a request.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum BootVolumeRefusal {
    /// The instance type publishes a different architecture.
    ArchitectureMismatch {
        /// Architecture the request asks for.
        requested_arch: String,
        /// Architecture the instance type provides.
        offered_arch: String,
    },
    /// The storage type is unavailable on the instance type or image.
    TypeUnavailable {
        /// Storage type that cannot be used.
        volume_type: BootVolumeType,
        /// Why the combination is refused.
        reason: String,
    },
    /// The size cannot hold the image's own root volume.
    BelowImageSize {
        /// Storage type being planned.
        volume_type: BootVolumeType,
        /// Size that was requested or defaulted, in bytes.
        size_bytes: u64,
        /// Image root size in bytes.
        image_size_bytes: u64,
    },
    /// The size falls outside the range the instance type accepts.
    SizeOutOfBounds {
        /// Storage type being planned.
        volume_type: BootVolumeType,
        /// Size that was requested or defaulted, in bytes.
        size_bytes: u64,
        /// Smallest accepted size in bytes.
        min_size: u64,
        /// Largest accepted size in bytes.
        max_size: u64,
    },
    /// The instance type publishes an empty range for the storage type.
    EmptyRange {
        /// Storage type whose range is empty.
        volume_type: BootVolumeType,
        /// Published minimum, which exceeds the maximum.
        min_size: u64,
        /// Published maximum, which is below the minimum.
        max_size: u64,
    },
    /// The size is not a multiple of the provider's increment.
    UnalignedSize {
        /// Size that failed alignment.
        size_bytes: u64,
        /// Required increment in bytes.
        alignment: u64,
    },
    /// A configured size could not be converted.
    InvalidSetting(BootVolumeError),
}
