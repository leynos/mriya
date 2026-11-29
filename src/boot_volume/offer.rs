//! Domain inputs describing what a type offers and what an image requires.
//!
//! A backend adapter translates its catalogue entry and its selected image
//! into these values; the resolver reads nothing else. Keeping them in one
//! module makes the vocabulary a new backend must supply visible in one place.

use super::types::ImageStorage;

/// An inclusive range of accepted volume sizes, in bytes.
///
/// # Examples
///
/// ```ignore
/// let range = SizeRange::new(10_000_000_000, 100_000_000_000);
/// assert!(range.contains(20_000_000_000));
/// assert!(!range.contains(5_000_000_000));
/// ```
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SizeRange {
    /// Smallest accepted size, in bytes.
    pub min_size: u64,
    /// Largest accepted size, in bytes.
    pub max_size: u64,
}

impl SizeRange {
    /// Creates an inclusive range.
    ///
    /// An inverted range is allowed here and refused by resolution as
    /// [`BootVolumeRefusal::EmptyRange`](super::BootVolumeRefusal::EmptyRange),
    /// so a catalogue that publishes one produces an error rather than a
    /// panic.
    #[must_use]
    pub const fn new(min_size: u64, max_size: u64) -> Self { Self { min_size, max_size } }

    /// Reports whether `size_bytes` is inside the inclusive range.
    ///
    /// For example, `SizeRange::new(5, 10)` contains 5 and 10 but not 11.
    #[must_use]
    pub const fn contains(self, size_bytes: u64) -> bool {
        size_bytes >= self.min_size && size_bytes <= self.max_size
    }
}

/// The storage an instance type offers, translated from a provider catalogue.
///
/// # Examples
///
/// ```ignore
/// let offer = InstanceStorageOffer {
///     local: Some(SizeRange::new(10_000_000_000, 100_000_000_000)),
///     block_storage: true,
///     block_storage_bounds: SizeRange::new(5_000_000_000, 15_000_000_000_000),
///     default_block_storage_floor: 10_000_000_000,
///     alignment_bytes: 512,
///     volumes: SizeRange::new(10_000_000_000, 100_000_000_000),
///     architecture: String::from("x86_64"),
/// };
/// assert!(offer.local.is_some());
/// ```
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct InstanceStorageOffer {
    /// Local-storage range, or `None` when the type offers no local storage.
    pub local: Option<SizeRange>,
    /// True when the type can attach Block Storage volumes.
    pub block_storage: bool,
    /// Range the provider sells for one Block Storage volume.
    ///
    /// This is provider policy supplied by the adapter; the resolver applies
    /// it to an SBS root instead of the type's total-local range.
    pub block_storage_bounds: SizeRange,
    /// Capacity a defaulted Block Storage volume will not go below, in bytes.
    pub default_block_storage_floor: u64,
    /// Increment every requested size must be a multiple of, in bytes.
    pub alignment_bytes: u64,
    /// Range the total size of the type's local volumes must fall within.
    ///
    /// The provider's first-party CLI sums only `l_ssd` volumes against this
    /// range; Block Storage is bounded by the provider-wide range instead.
    pub volumes: SizeRange,
    /// Architecture the type provides; empty when the provider did not say.
    pub architecture: String,
}

/// The facts resolution needs about the image being booted.
///
/// # Examples
///
/// ```ignore
/// let image = ImageFacts {
///     size_bytes: 10_000_000_000,
///     storage: ImageStorage::new(true, true),
///     volume_type: "unified",
/// };
/// assert!(image.storage.supports(BootVolumeType::Sbs));
/// ```
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ImageFacts<'a> {
    /// Size of the image's own root volume, in bytes.
    pub size_bytes: u64,
    /// Storage kinds the image can be booted from.
    pub storage: ImageStorage,
    /// Provider identifier of the image's root type, for error messages.
    pub volume_type: &'a str,
}
