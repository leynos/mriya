//! Provider-neutral boot-volume resolution policy.
//!
//! Resolution takes what the profile asked for, the storage an instance type
//! offers, and the facts about the image's own root volume, and produces
//! either a plan the provider will accept or a refusal naming the rule that
//! rejected it. Everything here is pure: a backend adapter translates its
//! catalogue and image data into [`InstanceStorageOffer`] and [`ImageFacts`],
//! then maps a [`BootVolumeRefusal`] into its own error type. That separation
//! keeps the selection and sizing policy testable without a provider, and lets
//! a second backend reuse it unchanged.
//!
//! # Rule order
//!
//! 1. Architecture: the instance type must offer the requested architecture.
//! 2. Storage availability: the requested type must exist on that instance type, and the image must
//!    be able to back it.
//! 3. Size bounds: the size must cover the image's own root volume, and sit inside the instance
//!    type's range for that storage type.
//! 4. Alignment: the size must be a multiple of the provider's 512-byte increment.
//!
//! Rule order matters for the message a user sees: a local request against a
//! type with no local storage reports the missing storage, not a size bound.

use super::{
    BYTES_PER_DECIMAL_GB,
    BootVolumePlan,
    BootVolumeRequest,
    BootVolumeType,
    CompatibilityDefault,
    SIZE_ALIGNMENT_BYTES,
    decimal_gb_to_bytes,
    offer::{ImageFacts, InstanceStorageOffer, SizeRange},
    refusal::BootVolumeRefusal,
};

/// Smallest Block Storage volume Scaleway sells, in bytes.
///
/// Source: Scaleway Block Storage FAQ, which states the minimum Block Storage
/// volume is 5 GB and the maximum is 15 TB
/// (<https://www.scaleway.com/en/docs/block-storage/faq/>). Expressed in
/// decimal GB, the unit this backend uses throughout for boot storage.
pub const SBS_MIN_SIZE_BYTES: u64 = 5_000_000_000;

/// Largest Block Storage volume Scaleway sells, in bytes.
///
/// Source: the same FAQ page; 15 TB decimal is 15 * 10^12 bytes. This is a
/// provider-wide bound, independent of the instance type's own
/// `volumes_constraint`.
pub const SBS_MAX_SIZE_BYTES: u64 = 15_000_000_000_000;

/// Capacity a defaulted Block Storage boot volume will not go below, in bytes.
///
/// Source: Scaleway Instances API, "Creating an Instance: the volumes object",
/// which states that an image label defaults to an `sbs_volume` "the size of
/// the OS (typically 10GB in most cases)". Defaulting to at least 10 GB
/// reproduces the documented behaviour instead of producing a disk smaller
/// than the operating system it must hold.
pub const SBS_DEFAULT_FLOOR_BYTES: u64 = 10_000_000_000;

/// Everything one resolution needs.
///
/// Grouping the inputs keeps each rule's signature short and lets the rules
/// read as methods on one subject rather than a chain of free functions.
///
/// # Examples
///
/// ```ignore
/// let resolution = Resolution {
///     request: &BootVolumeRequest::default(),
///     offer: &offer,
///     image,
///     requested_architecture: "x86_64",
/// };
/// ```
#[derive(Clone, Copy, Debug)]
pub struct Resolution<'a> {
    /// What the profile asked for.
    pub request: &'a BootVolumeRequest,
    /// Storage the instance type offers.
    pub offer: &'a InstanceStorageOffer,
    /// What the selected image can do.
    pub image: ImageFacts<'a>,
    /// CPU architecture the request asks for.
    pub requested_architecture: &'a str,
}

/// Refuses a type whose published architecture is not the one requested.
///
/// A catalogue entry that omits the architecture is accepted: absence means
/// the provider did not say, not that it disagrees.
///
/// # Errors
///
/// Returns [`BootVolumeRefusal::ArchitectureMismatch`] when `offered` is
/// non-empty and differs from `requested`.
///
/// For example, an `arm64` type asked for by an `x86_64` request is refused.
pub fn ensure_architecture(offered: &str, requested: &str) -> Result<(), BootVolumeRefusal> {
    if offered.is_empty() || offered == requested {
        return Ok(());
    }
    Err(BootVolumeRefusal::ArchitectureMismatch {
        requested_arch: requested.to_owned(),
        offered_arch: offered.to_owned(),
    })
}

/// Resolves a boot-volume plan from a profile request, an instance type's
/// storage offer, and the image's root facts.
///
/// # Errors
///
/// Returns the first rule that refuses the request, in the order documented at
/// the module level. Every refusal names the fact a user must change.
///
/// # Examples
///
/// ```
/// use mriya::boot_volume::{
///     BootVolumeRequest,
///     BootVolumeType,
///     ImageFacts,
///     ImageStorage,
///     InstanceStorageOffer,
///     Resolution,
///     SizeRange,
///     resolve_boot_volume,
/// };
///
/// let request = BootVolumeRequest::new(BootVolumeType::Sbs, 20);
/// let offer = InstanceStorageOffer {
///     local: None,
///     block_storage: true,
///     volumes: SizeRange::new(5_000_000_000, 100_000_000_000),
///     architecture: String::from("x86_64"),
/// };
/// let image = ImageFacts {
///     size_bytes: 10_000_000_000,
///     storage: ImageStorage::new(true, true),
///     volume_type: "unified",
/// };
/// let plan = resolve_boot_volume(Resolution {
///     request: &request,
///     offer: &offer,
///     image,
///     requested_architecture: "x86_64",
/// })
/// .expect("a 20 GB Block Storage plan is inside every bound");
/// assert_eq!(plan.volume_type, BootVolumeType::Sbs);
/// assert_eq!(plan.size_bytes, 20_000_000_000);
/// ```
pub fn resolve_boot_volume(
    resolution: Resolution<'_>,
) -> Result<BootVolumePlan, BootVolumeRefusal> {
    ensure_architecture(
        &resolution.offer.architecture,
        resolution.requested_architecture,
    )?;

    let (volume_type, type_was_defaulted) = resolution.choose_type()?;
    let size_bytes = resolution.choose_size(volume_type)?;
    ensure_aligned(size_bytes)?;

    Ok(BootVolumePlan::new(
        volume_type,
        size_bytes,
        CompatibilityDefault {
            volume_type: type_was_defaulted,
            size: resolution.request.size_gb.is_none(),
        },
    ))
}

impl Resolution<'_> {
    /// Reports whether the type offers local storage at all.
    const fn offers_local(&self) -> bool { self.offer.local.is_some() }

    /// Reports whether the type can attach Block Storage.
    const fn offers_sbs(&self) -> bool { self.offer.block_storage }

    /// Reports whether the type offers `volume_type`.
    const fn offers(&self, volume_type: BootVolumeType) -> bool {
        match volume_type {
            BootVolumeType::Local => self.offers_local(),
            BootVolumeType::Sbs => self.offers_sbs(),
        }
    }

    /// The size range that applies to `volume_type`.
    ///
    /// A local root must satisfy both the type's per-volume local range and
    /// the range the provider applies to the total local volume size, so the
    /// two are intersected. Block Storage is bounded by the provider-wide
    /// range instead: the first-party CLI counts only local volumes against
    /// the general range, so applying it to SBS could refuse disks that client
    /// would otherwise send. The API's own SBS contract remains unverified.
    fn bounds(&self, volume_type: BootVolumeType) -> Option<SizeRange> {
        match volume_type {
            BootVolumeType::Local => self.offer.local.map(|local| SizeRange {
                min_size: local.min_size.max(self.offer.volumes.min_size),
                max_size: local.max_size.min(self.offer.volumes.max_size),
            }),
            BootVolumeType::Sbs => Some(SizeRange::new(SBS_MIN_SIZE_BYTES, SBS_MAX_SIZE_BYTES)),
        }
    }

    /// Picks the storage type, refusing an unavailable one and applying the
    /// documented default when the profile named none.
    ///
    /// Returns the chosen type and whether it came from the default.
    fn choose_type(&self) -> Result<(BootVolumeType, bool), BootVolumeRefusal> {
        if let Some(wanted) = self.request.volume_type {
            self.ensure_type_usable(wanted)?;
            return Ok((wanted, false));
        }

        // Documented default: local when the type offers local storage and the
        // image can be booted from it, which is what the provider does for a
        // marketplace image ID; Block Storage otherwise.
        let chosen = if self.offers_local() && self.image.storage.local {
            BootVolumeType::Local
        } else {
            BootVolumeType::Sbs
        };
        self.ensure_type_usable(chosen)?;
        Ok((chosen, true))
    }

    /// Refuses a storage type the instance type or the image cannot provide.
    fn ensure_type_usable(&self, wanted: BootVolumeType) -> Result<(), BootVolumeRefusal> {
        if !self.offers(wanted) {
            return Err(BootVolumeRefusal::TypeUnavailable {
                volume_type: wanted,
                reason: String::from("the instance type does not offer this storage"),
            });
        }
        if !self.image.storage.supports(wanted) {
            return Err(BootVolumeRefusal::TypeUnavailable {
                volume_type: wanted,
                reason: format!(
                    "image root type '{}' supports {}",
                    self.image.volume_type,
                    self.image.storage.describe()
                ),
            });
        }
        Ok(())
    }

    /// Picks the capacity, refusing one that cannot hold the image or that
    /// falls outside the instance type's range.
    fn choose_size(&self, volume_type: BootVolumeType) -> Result<u64, BootVolumeRefusal> {
        let size_bytes = match self.request.size_gb {
            Some(size_gb) => {
                decimal_gb_to_bytes(size_gb).map_err(BootVolumeRefusal::InvalidSetting)?
            }
            None => self.default_size(volume_type)?,
        };

        if size_bytes < self.image.size_bytes {
            return Err(BootVolumeRefusal::BelowImageSize {
                volume_type,
                size_bytes,
                image_size_bytes: self.image.size_bytes,
            });
        }

        let bounds = self.bounds_or_unavailable(volume_type)?;
        if !bounds.contains(size_bytes) {
            return Err(BootVolumeRefusal::SizeOutOfBounds {
                volume_type,
                size_bytes,
                min_size: bounds.min_size,
                max_size: bounds.max_size,
            });
        }

        Ok(size_bytes)
    }

    /// Chooses the capacity used when the profile named none.
    ///
    /// Local defaults to the maximum the local and general ranges allow, which
    /// is what the provider does for a marketplace image ID on a local-storage
    /// type. Block Storage defaults to the larger of the image's root volume
    /// and [`SBS_DEFAULT_FLOOR_BYTES`], rounded up to a whole decimal gigabyte
    /// and bounded by the provider-wide Block Storage range.
    fn default_size(&self, volume_type: BootVolumeType) -> Result<u64, BootVolumeRefusal> {
        let bounds = self.bounds_or_unavailable(volume_type)?;

        Ok(match volume_type {
            BootVolumeType::Local => bounds.max_size,
            BootVolumeType::Sbs => {
                let floor = self.image.size_bytes.max(SBS_DEFAULT_FLOOR_BYTES);
                round_up_to_decimal_gb(floor).clamp(bounds.min_size, bounds.max_size)
            }
        })
    }

    /// Returns the type's bounds, or the refusal that says it publishes none.
    ///
    /// An empty intersection — a local per-volume range that does not overlap
    /// the general total-local range — is refused here rather than passed on,
    /// because selecting a default inside an empty range would have to panic.
    fn bounds_or_unavailable(
        &self,
        volume_type: BootVolumeType,
    ) -> Result<SizeRange, BootVolumeRefusal> {
        let bounds =
            self.bounds(volume_type)
                .ok_or_else(|| BootVolumeRefusal::TypeUnavailable {
                    volume_type,
                    reason: String::from("the instance type publishes no size range for it"),
                })?;
        if bounds.min_size > bounds.max_size {
            return Err(BootVolumeRefusal::EmptyRange {
                volume_type,
                min_size: bounds.min_size,
                max_size: bounds.max_size,
            });
        }
        Ok(bounds)
    }
}

/// Rounds a byte size up to the next whole decimal gigabyte.
///
/// For example, `20_000_000_001` becomes `21_000_000_000`, and an exact multiple is
/// unchanged.
const fn round_up_to_decimal_gb(size_bytes: u64) -> u64 {
    size_bytes.div_ceil(BYTES_PER_DECIMAL_GB) * BYTES_PER_DECIMAL_GB
}

/// Refuses a size the provider would reject as misaligned.
///
/// A whole decimal gigabyte is 10^9 bytes, which is `512 * 1_953_125`, so every
/// size this policy constructs from whole gigabytes is already aligned. This
/// check exists for sizes that come from the catalogue instead, such as a
/// local default taken from a type's published maximum.
const fn ensure_aligned(size_bytes: u64) -> Result<(), BootVolumeRefusal> {
    if size_bytes.is_multiple_of(SIZE_ALIGNMENT_BYTES) {
        return Ok(());
    }
    Err(BootVolumeRefusal::UnalignedSize {
        size_bytes,
        alignment: SIZE_ALIGNMENT_BYTES,
    })
}

#[cfg(test)]
#[path = "../boot_volume_resolve_tests.rs"]
mod unit_tests;

#[cfg(test)]
#[path = "../boot_volume_resolve_property_tests.rs"]
mod property_tests;
