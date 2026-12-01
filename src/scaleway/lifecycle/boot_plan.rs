//! Scaleway translation for the provider-neutral boot-volume resolver.
//!
//! The selection and sizing policy lives in [`crate::boot_volume`]. This
//! module translates one zone catalogue entry and one image's root facts into
//! the domain inputs, then maps a domain refusal into the Scaleway backend's
//! error type, adding the commercial type and provider identifiers an operator
//! needs. Keeping the policy out of this module is what lets it be tested
//! exhaustively without a provider, and lets a second backend reuse it.

use crate::{
    boot_volume::{
        self,
        BootVolumePlan,
        BootVolumeRefusal,
        BootVolumeRequest,
        BootVolumeType,
        ImageStorage,
        InstanceStorageOffer,
        SizeRange,
    },
    scaleway::{
        ScalewayBackendError,
        describe_image_storage,
        lifecycle::products::ProductServerType,
        provider_id,
    },
};

/// Smallest Block Storage volume the provider sells, in bytes.
///
/// Source: Scaleway Block Storage FAQ, which states the minimum Block Storage
/// volume is 5 GB and the maximum is 15 TB
/// (<https://www.scaleway.com/en/docs/block-storage/faq/>).
pub(in crate::scaleway) const SBS_MIN_SIZE_BYTES: u64 = 5_000_000_000;

/// Largest Block Storage volume the provider sells, in bytes.
///
/// Source: the same FAQ page; 15 TB decimal is 15 * 10^12 bytes. This is a
/// provider-wide bound, independent of the instance type's own
/// `volumes_constraint`.
pub(in crate::scaleway) const SBS_MAX_SIZE_BYTES: u64 = 15_000_000_000_000;

/// Capacity a defaulted Block Storage boot volume will not go below, in bytes.
///
/// Source: Scaleway Instances API, "Creating an Instance: the volumes object",
/// which states that an image label defaults to an `sbs_volume` "the size of
/// the OS (typically 10GB in most cases)".
pub(in crate::scaleway) const SBS_DEFAULT_FLOOR_BYTES: u64 = 10_000_000_000;

/// Smallest size increment the provider accepts, in bytes.
pub(in crate::scaleway) const SIZE_ALIGNMENT_BYTES: u64 = 512;

/// The facts resolution needs about the image being booted.
#[derive(Clone, Copy, Debug)]
pub(in crate::scaleway) struct ImageFacts<'a> {
    /// Size of the image's own root volume, in bytes.
    pub(in crate::scaleway) size_bytes: u64,
    /// Storage kinds the image can be booted from.
    pub(in crate::scaleway) storage: ImageStorage,
    /// Provider identifier of the image's root type, for error messages.
    pub(in crate::scaleway) volume_type: &'a str,
}

/// Everything one resolution needs.
///
/// Grouping the inputs keeps each rule's signature short and lets the rules
/// read as methods on one subject rather than a chain of free functions.
#[derive(Clone, Copy, Debug)]
pub(in crate::scaleway) struct Resolution<'a> {
    /// Commercial type being requested, used only in error messages.
    pub(in crate::scaleway) instance_type: &'a str,
    /// What the profile asked for.
    pub(in crate::scaleway) request: &'a BootVolumeRequest,
    /// The zone catalogue entry for the instance type.
    pub(in crate::scaleway) product: &'a ProductServerType,
    /// What the selected image can do.
    pub(in crate::scaleway) image: ImageFacts<'a>,
    /// CPU architecture the request asks for.
    pub(in crate::scaleway) requested_architecture: &'a str,
}

/// Refuses a type whose published architecture is not the one requested.
///
/// This is separate from [`Resolution`] because it depends on nothing but the
/// catalogue entry and the request, so a caller can check it before spending an
/// image lookup.
///
/// # Errors
///
/// Returns [`ScalewayBackendError::BootVolumeArchitectureMismatch`] when the
/// catalogue publishes a different architecture.
///
/// For example, an `arm64` type asked for by an `x86_64` request is refused.
pub(in crate::scaleway) fn ensure_architecture(
    instance_type: &str,
    product: &ProductServerType,
    requested_architecture: &str,
) -> Result<(), ScalewayBackendError> {
    boot_volume::ensure_architecture(&product.arch, requested_architecture)
        .map_err(|refusal| map_refusal(instance_type, refusal))
}

/// Resolves a boot-volume plan from a profile request, a catalogue entry, and
/// the image's root facts.
///
/// # Errors
///
/// Returns the first rule that refuses the request, in the order documented in
/// [`crate::boot_volume`]. Every refusal names the setting a user must change.
///
/// # Examples
///
/// ```ignore
/// // A fully explicit local plan inside every bound is accepted unchanged and
/// // records no compatibility default.
/// let plan = resolve_boot_volume(Resolution {
///     instance_type: "DEV1-S",
///     request: &request,
///     product: &product,
///     image: ImageFacts { size_bytes: 10_000_000_000, ..image },
///     requested_architecture: "x86_64",
/// })?;
/// assert_eq!(plan.volume_type, BootVolumeType::Local);
/// assert!(!plan.compatibility_default.has_default());
/// ```
pub(in crate::scaleway) fn resolve_boot_volume(
    resolution: Resolution<'_>,
) -> Result<BootVolumePlan, ScalewayBackendError> {
    let offer = storage_offer(resolution.product);
    boot_volume::resolve_boot_volume(boot_volume::Resolution {
        request: resolution.request,
        offer: &offer,
        image: boot_volume::ImageFacts {
            size_bytes: resolution.image.size_bytes,
            storage: resolution.image.storage,
            volume_type: resolution.image.volume_type,
        },
        requested_architecture: resolution.requested_architecture,
    })
    .map_err(|refusal| map_refusal(resolution.instance_type, refusal))
}

/// Translates a catalogue entry into the domain's storage offer.
///
/// The catalogue's local constraint is optional, and a published range with no
/// positive capacity is treated as no local storage: selecting it by default
/// would fail instead of falling back to Block Storage.
fn storage_offer(product: &ProductServerType) -> InstanceStorageOffer {
    InstanceStorageOffer {
        local: product
            .local_constraint()
            .map(|sizes| SizeRange::new(sizes.min_size, sizes.max_size)),
        block_storage: product.supports_block_storage(),
        block_storage_bounds: SizeRange::new(SBS_MIN_SIZE_BYTES, SBS_MAX_SIZE_BYTES),
        default_block_storage_floor: SBS_DEFAULT_FLOOR_BYTES,
        alignment_bytes: SIZE_ALIGNMENT_BYTES,
        volumes: SizeRange::new(
            product.volumes_constraint.min_size,
            product.volumes_constraint.max_size,
        ),
        architecture: product.arch.clone(),
    }
}

/// Adds the commercial type and provider wording to a domain refusal.
fn map_refusal(instance_type: &str, refusal: BootVolumeRefusal) -> ScalewayBackendError {
    match refusal {
        size @ (BootVolumeRefusal::BelowImageSize { .. }
        | BootVolumeRefusal::SizeOutOfBounds { .. }
        | BootVolumeRefusal::UnalignedSize { .. }) => map_size_refusal(instance_type, size),
        other => map_other_refusal(instance_type, other),
    }
}

/// Maps the boot-volume size refusals into their nested error.
fn map_size_refusal(instance_type: &str, refusal: BootVolumeRefusal) -> ScalewayBackendError {
    match refusal {
        BootVolumeRefusal::BelowImageSize {
            volume_type,
            size_bytes,
            image_size_bytes,
        } => ScalewayBackendError::BootVolumeSize(
            crate::scaleway::BootVolumeSizeError::BootVolumeBelowImageSize {
                instance_type: instance_type.to_owned(),
                volume_type: provider_id(volume_type).to_owned(),
                size_bytes,
                image_size_bytes,
            },
        ),
        BootVolumeRefusal::SizeOutOfBounds {
            volume_type,
            size_bytes,
            min_size,
            max_size,
        } => ScalewayBackendError::BootVolumeSize(
            crate::scaleway::BootVolumeSizeError::BootVolumeSizeOutOfBounds {
                instance_type: instance_type.to_owned(),
                volume_type: provider_id(volume_type).to_owned(),
                size_bytes,
                min_size,
                max_size,
            },
        ),
        BootVolumeRefusal::UnalignedSize {
            size_bytes,
            alignment,
        } => ScalewayBackendError::BootVolumeSize(
            crate::scaleway::BootVolumeSizeError::BootVolumeSizeUnaligned {
                size_bytes,
                alignment,
            },
        ),
        other => map_other_refusal(instance_type, other),
    }
}

/// Maps every non-size refusal into its provider error.
fn map_other_refusal(instance_type: &str, refusal: BootVolumeRefusal) -> ScalewayBackendError {
    match refusal {
        BootVolumeRefusal::ArchitectureMismatch {
            requested_arch,
            offered_arch,
        } => ScalewayBackendError::BootVolumeArchitectureMismatch {
            instance_type: instance_type.to_owned(),
            requested_arch,
            offered_arch,
        },
        BootVolumeRefusal::TypeUnavailable {
            volume_type,
            reason,
        } => ScalewayBackendError::BootVolumeTypeUnavailable {
            instance_type: instance_type.to_owned(),
            volume_type: provider_id(volume_type).to_owned(),
            reason: describe_unavailable(reason),
        },
        BootVolumeRefusal::EmptyRange {
            volume_type,
            min_size,
            max_size,
        } => ScalewayBackendError::BootVolumeInvalid {
            message: empty_range_message(instance_type, volume_type, min_size, max_size),
        },
        BootVolumeRefusal::ImageTooLarge {
            volume_type,
            size_bytes,
            max_size,
        } => ScalewayBackendError::BootVolumeInvalid {
            message: image_too_large_message(volume_type, size_bytes, max_size),
        },
        BootVolumeRefusal::InvalidSetting(error) => ScalewayBackendError::BootVolumeInvalid {
            message: error.to_string(),
        },
        size @ (BootVolumeRefusal::BelowImageSize { .. }
        | BootVolumeRefusal::SizeOutOfBounds { .. }
        | BootVolumeRefusal::UnalignedSize { .. }) => map_size_refusal(instance_type, size),
    }
}

/// Formats a type-unavailable reason with the provider's identifiers.
fn describe_unavailable(reason: boot_volume::TypeUnavailableReason) -> String {
    match reason {
        boot_volume::TypeUnavailableReason::InstanceTypeLacksStorage => {
            String::from("the instance type does not offer this storage")
        }
        boot_volume::TypeUnavailableReason::ImageCannotBack {
            image_volume_type,
            supported,
        } => format!(
            "image root type '{image_volume_type}' supports {}",
            describe_image_storage(supported)
        ),
    }
}

/// Formats an image-too-large refusal with the provider's identifier.
fn image_too_large_message(volume_type: BootVolumeType, size_bytes: u64, max_size: u64) -> String {
    format!(
        "image root volume of {size_bytes} bytes exceeds the {max_size} byte \
         maximum for a {} boot volume",
        provider_id(volume_type)
    )
}

/// Formats an empty-range refusal with the provider's identifier.
fn empty_range_message(
    instance_type: &str,
    volume_type: BootVolumeType,
    min_size: u64,
    max_size: u64,
) -> String {
    format!(
        "instance type '{instance_type}' publishes an empty {} range: \
         {min_size}..={max_size} bytes",
        provider_id(volume_type)
    )
}
