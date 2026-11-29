//! Boot-storage domain model shared by every backend.
//!
//! A boot volume is the disk an instance starts from, and it is separate from
//! any retained cache volume: the cache is attached for reuse across runs,
//! while the boot volume is scoped to one instance. Keeping the two apart in
//! the type system is what stops a cache volume ID being sent where a boot
//! specification belongs.
//!
//! Deleting an instance is *attempted* as part of teardown, but removal of the
//! boot volume is not yet guaranteed: Scaleway's own documentation disagrees
//! about whether a Block Storage root survives a server delete, and
//! ownership-aware cleanup is tracked in issue #154.
//!
//! Sizes here are decimal gigabytes (10^9 bytes), the unit Scaleway's
//! published examples use. The cache volume's own `mriya init` size keeps its
//! binary GiB conversion; that is a different setting with a different unit,
//! and the two are deliberately not interchangeable.
//!
//! The module is provider-neutral: it names storage kinds and carries typed
//! facts, but it does not parse provider identifiers, serialise a wire format,
//! or know a provider's bounds. An adapter supplies those through
//! [`InstanceStorageOffer`], [`ImageFacts`], and [`Resolution`], and converts a
//! [`BootVolumeRefusal`] into its own error text.

mod allocation;
mod measurement;
mod offer;
mod plan;
mod refusal;
mod resolve;
mod types;

pub use allocation::{BootVolumeAllocation, BootVolumeMismatch, RootVolume};
pub use measurement::{BYTES_PER_DECIMAL_GB, SIZE_ALIGNMENT_BYTES, decimal_gb_to_bytes};
pub use offer::{ImageFacts, InstanceStorageOffer, SizeRange};
pub use plan::{BootVolumePlan, CompatibilityDefault};
pub use refusal::{BootVolumeRefusal, TypeUnavailableReason};
pub use resolve::{Resolution, ensure_architecture, resolve_boot_volume};
pub use types::{BootVolumeError, BootVolumeRequest, ImageStorage};

/// The storage kind a boot volume uses.
///
/// The variants are provider-neutral; an adapter maps them to the identifiers
/// its API accepts.
///
/// # Examples
///
/// ```ignore
/// // A local boot volume is distinct from a retained cache volume.
/// assert_eq!(BootVolumeType::Local.label(), "local");
/// ```
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum BootVolumeType {
    /// Local SSD.
    Local,
    /// Block Storage.
    Sbs,
}

impl BootVolumeType {
    /// A short human label such as `local` or `sbs`.
    ///
    /// For example, [`BootVolumeType::Local`] yields `local`.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Local => "local",
            Self::Sbs => "sbs",
        }
    }
}

#[cfg(test)]
#[path = "../boot_volume_tests.rs"]
mod tests;
