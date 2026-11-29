//! Volume types shared by the cache attachment and reconciliation paths.

use crate::ownership::StorageFamily;

/// The cache volume and root volume to attach, with the cache's API family.
#[derive(Clone, Copy, Debug)]
pub(in crate::scaleway) struct CacheAttachment<'a> {
    /// Identifier of the cache volume to attach.
    pub(in crate::scaleway) volume_id: &'a str,
    /// Identifier of the server's root volume, which must be kept.
    pub(in crate::scaleway) root_volume_id: &'a str,
    /// API family that owns the cache volume.
    pub(in crate::scaleway) family: StorageFamily,
    /// API family that owns the root volume, which must be re-sent.
    pub(in crate::scaleway) root_family: StorageFamily,
}

/// A provider volume type the Instances API can record.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(in crate::scaleway) enum InstanceVolumeType {
    /// Local SSD.
    Local,
    /// Basic Block Storage.
    Basic,
}

impl InstanceVolumeType {
    /// Returns the provider's name for this type.
    pub(in crate::scaleway) const fn as_str(self) -> &'static str {
        match self {
            Self::Local => "l_ssd",
            Self::Basic => "b_ssd",
        }
    }
}

/// Volume types the Instances API can record for this backend.
///
/// A listing must name them explicitly: the provider defaults the
/// `volume_type` filter to `l_ssd`, which would hide a `b_ssd` volume.
pub(in crate::scaleway) const INSTANCE_VOLUME_TYPES: &[InstanceVolumeType] =
    &[InstanceVolumeType::Local, InstanceVolumeType::Basic];
