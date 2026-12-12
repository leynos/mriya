//! Boot-volume size refusals.
//!
//! Kept as a nested error so the main provider error stays within the module
//! size budget; each variant keeps the message an operator needs.

use thiserror::Error;

use super::ScalewayBackendError;

/// A boot-volume size the provider cannot accept.
#[derive(Clone, Debug, Eq, Error, PartialEq)]
pub enum BootVolumeSizeError {
    /// Raised when the requested size cannot hold the image.
    #[error(
        "boot volume of {size_bytes} bytes is smaller than the image's \
         {image_size_bytes} byte root volume, which a {volume_type} boot disk \
         on instance type '{instance_type}' must cover; increase \
         SCW_BOOT_VOLUME_SIZE_GB"
    )]
    BootVolumeBelowImageSize {
        /// Requested commercial type.
        instance_type: String,
        /// Storage type being planned.
        volume_type: String,
        /// Requested size in bytes.
        size_bytes: u64,
        /// Image root size in bytes.
        image_size_bytes: u64,
    },
    /// Raised when the requested size falls outside the accepted range.
    #[error(
        "boot volume of {size_bytes} bytes is outside the {min_size}..={max_size} \
         byte range instance type '{instance_type}' accepts for {volume_type}; \
         set SCW_BOOT_VOLUME_SIZE_GB inside that range"
    )]
    BootVolumeSizeOutOfBounds {
        /// Requested commercial type.
        instance_type: String,
        /// Storage type being planned.
        volume_type: String,
        /// Requested size in bytes.
        size_bytes: u64,
        /// Smallest accepted size in bytes.
        min_size: u64,
        /// Largest accepted size in bytes.
        max_size: u64,
    },
    /// Raised when a computed size is not a multiple of the provider's
    /// 512-byte increment.
    #[error(
        "boot volume size {size_bytes} is not a multiple of {alignment} bytes; \
         set SCW_BOOT_VOLUME_SIZE_GB to a whole-gigabyte size"
    )]
    BootVolumeSizeUnaligned {
        /// Size that failed alignment.
        size_bytes: u64,
        /// Required increment in bytes.
        alignment: u64,
    },
}

impl From<BootVolumeSizeError> for ScalewayBackendError {
    fn from(value: BootVolumeSizeError) -> Self { Self::BootVolumeSize(value) }
}
