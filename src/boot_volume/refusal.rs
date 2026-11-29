//! Why the provider-neutral boot-volume resolver refused a request.
//!
//! The refusal names the rule and the facts it read, but not the commercial
//! type or the image identifier: a backend adapter adds those when it maps the
//! refusal into its own error, so the domain stays free of provider wording.

use std::fmt::{Display, Formatter};

use thiserror::Error;

use super::{BootVolumeError, BootVolumeType, ImageStorage};

/// Why the instance type or image cannot provide the requested storage.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum TypeUnavailableReason {
    /// The instance type publishes no range for the storage type.
    InstanceTypeLacksStorage,
    /// The image's own root cannot back the storage type.
    ImageCannotBack {
        /// Provider identifier of the image's root type.
        image_volume_type: String,
        /// Storage kinds the image can back.
        supported: ImageStorage,
    },
}

impl Display for TypeUnavailableReason {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::InstanceTypeLacksStorage => {
                formatter.write_str("the instance type does not offer this storage")
            }
            Self::ImageCannotBack {
                image_volume_type,
                supported,
            } => write!(
                formatter,
                "image root type '{image_volume_type}' supports {}",
                storage_labels(*supported)
            ),
        }
    }
}

/// Names the storage kinds an image can back, without provider identifiers.
///
/// For example, a local-only image yields `local storage`.
const fn storage_labels(storage: ImageStorage) -> &'static str {
    match (storage.local, storage.sbs) {
        (true, true) => "local and Block Storage",
        (true, false) => "local storage",
        (false, true) => "Block Storage",
        (false, false) => "no storage",
    }
}

/// Why resolution refused a request.
#[derive(Clone, Debug, Eq, Error, PartialEq)]
pub enum BootVolumeRefusal {
    /// The instance type publishes a different architecture.
    #[error(
        "instance type offers architecture '{offered_arch}', but the request asks \
         for '{requested_arch}'"
    )]
    ArchitectureMismatch {
        /// Architecture the request asks for.
        requested_arch: String,
        /// Architecture the instance type provides.
        offered_arch: String,
    },
    /// The storage type is unavailable on the instance type or image.
    #[error("cannot use a {volume_type:?} boot volume: {reason}")]
    TypeUnavailable {
        /// Storage type that cannot be used.
        volume_type: BootVolumeType,
        /// Why the combination is refused.
        reason: TypeUnavailableReason,
    },
    /// The size cannot hold the image's own root volume.
    #[error(
        "a {volume_type:?} boot volume of {size_bytes} bytes is smaller than the \
         image's {image_size_bytes} byte root volume"
    )]
    BelowImageSize {
        /// Storage type being planned.
        volume_type: BootVolumeType,
        /// Size that was requested or defaulted, in bytes.
        size_bytes: u64,
        /// Image root size in bytes.
        image_size_bytes: u64,
    },
    /// The size falls outside the range the instance type accepts.
    #[error(
        "a {volume_type:?} boot volume of {size_bytes} bytes is outside the \
         {min_size}..={max_size} byte range"
    )]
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
    #[error(
        "the instance type publishes an empty {volume_type:?} range: \
         {min_size}..={max_size} bytes"
    )]
    EmptyRange {
        /// Storage type whose range is empty.
        volume_type: BootVolumeType,
        /// Published minimum, which exceeds the maximum.
        min_size: u64,
        /// Published maximum, which is below the minimum.
        max_size: u64,
    },
    /// The size is not a multiple of the provider's increment.
    #[error("a boot volume size of {size_bytes} bytes is not a multiple of {alignment} bytes")]
    UnalignedSize {
        /// Size that failed alignment.
        size_bytes: u64,
        /// Required increment in bytes.
        alignment: u64,
    },
    /// The image's own root is larger than the storage type can ever accept.
    #[error(
        "the image's {size_bytes} byte root exceeds the {max_size} byte maximum \
         for a {volume_type:?} boot volume"
    )]
    ImageTooLarge {
        /// Storage type being planned.
        volume_type: BootVolumeType,
        /// Image root size in bytes.
        size_bytes: u64,
        /// Largest size the storage type accepts.
        max_size: u64,
    },
    /// A configured size could not be converted.
    #[error(transparent)]
    InvalidSetting(#[from] BootVolumeError),
}
