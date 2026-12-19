//! Volume lifecycle abstractions for persistent cache storage.

use std::fmt;

use crate::{
    backend::{Backend, BackendFuture},
    ownership::{Disposition, LedgerError, ResourceLedger, ResourceRef},
};

/// Parameters required to create a persistent volume.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct VolumeRequest {
    /// Human-friendly volume name.
    pub name: String,
    /// Size in bytes.
    pub size_bytes: u64,
    /// Target availability zone.
    pub zone: String,
    /// Project identifier used for billing and ownership.
    pub project_id: String,
    /// Optional organization identifier retained on the request model.
    ///
    /// Create requests do not forward it: the Instances API accepts precisely
    /// one of `project` and `organization`, and the project alone selects the
    /// scope.
    pub organisation_id: Option<String>,
}

impl VolumeRequest {
    /// Creates a new volume request, trimming string fields.
    #[must_use]
    pub fn new(
        name: impl Into<String>,
        size_bytes: u64,
        zone: impl Into<String>,
        project_id: impl Into<String>,
    ) -> Self {
        Self {
            name: name.into().trim().to_owned(),
            size_bytes,
            zone: zone.into().trim().to_owned(),
            project_id: project_id.into().trim().to_owned(),
            organisation_id: None,
        }
    }

    /// Sets the optional organization identifier, which a create request does
    /// not forward.
    #[must_use]
    pub fn organisation_id(mut self, value: Option<String>) -> Self {
        self.organisation_id = value.map(|id| id.trim().to_owned());
        self
    }
}

/// Handle returned after creating a volume.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct VolumeHandle {
    /// Provider-specific volume identifier.
    pub id: String,
    /// Zone where the volume was created.
    pub zone: String,
}

impl VolumeHandle {
    /// Creates a handle from its identifier and zone.
    ///
    /// # Parameters
    ///
    /// - `id`: the provider-specific volume identifier.
    /// - `zone`: the availability zone that owns the volume.
    ///
    /// # Returns
    ///
    /// A handle naming the volume for later ownership recording and cleanup.
    #[must_use]
    pub fn new(id: impl Into<String>, zone: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            zone: zone.into(),
        }
    }

    /// Records this volume as owned by the allocation.
    ///
    /// The reference names the Instances storage family, so cleanup calls the
    /// API that actually owns the volume, and the write is durable: a volume
    /// created for `init` belongs to the run until formatting succeeds, and a
    /// later failure must not leave an unformatted orphan merely because the
    /// journal write was lost.
    ///
    /// # Parameters
    ///
    /// - `ledger`: the allocation's resource ledger. It must be the ledger that cleanup will later
    ///   act on.
    ///
    /// # Returns
    ///
    /// `Ok(())` once the owned volume has been recorded, including in the
    /// durable journal when the ledger has one.
    ///
    /// # Errors
    ///
    /// Returns [`LedgerError::Persist`] when the journal write fails. The
    /// in-memory record is still updated so this process can clean the volume
    /// up, but the caller must not treat the allocation as durably recorded.
    pub fn record_owned(&self, ledger: &ResourceLedger) -> Result<(), LedgerError> {
        ledger.record_durable(
            ResourceRef::instance_volume(&self.id, &self.zone),
            Disposition::Owned,
        )
    }
}

/// Guest device path under which an attached volume is presented.
///
/// The provider adapter constructs the path, keeping vendor device-path
/// prefixes out of the domain.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DeviceRef(String);

impl DeviceRef {
    /// Creates a device reference from its guest path.
    ///
    /// # Parameters
    ///
    /// - `device`: guest-facing device path or identifier.
    ///
    /// # Returns
    ///
    /// A typed device reference for the format command.
    #[must_use]
    pub fn new(device: impl Into<String>) -> Self { Self(device.into()) }

    /// Returns the device path as a string slice.
    #[must_use]
    pub fn as_str(&self) -> &str { &self.0 }
}

impl fmt::Display for DeviceRef {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

/// Backend operations required for volume management.
pub trait VolumeBackend: Backend {
    /// Returns the guest device path for `volume_id` once attached.
    ///
    /// # Parameters
    ///
    /// - `volume_id`: provider identifier of the volume to format.
    ///
    /// # Returns
    ///
    /// The provider-specific device reference used by the format command.
    fn device_ref(&self, volume_id: &str) -> DeviceRef;

    /// Creates a new volume and returns its handle.
    ///
    /// The volume is recorded in `ledger` as `Owned` before this call returns,
    /// including when a later step of the caller fails. Detaching a retained
    /// volume is part of [`Backend::cleanup`], not a separate operation.
    ///
    /// # Parameters
    ///
    /// - `request`: the name, size, zone, and project of the volume to create.
    /// - `ledger`: the allocation's resource ledger, which receives the owned volume before the
    ///   handle is returned.
    ///
    /// # Returns
    ///
    /// A future resolving to the created volume's handle once the provider has
    /// confirmed it and the ledger has recorded it.
    ///
    /// # Errors
    ///
    /// Returns `Self::Error` when the provider cannot allocate the volume, or
    /// when the allocation succeeded but the ledger cannot record it. An
    /// implementation must attempt the record on the allocation path so a
    /// caller never receives an unrecorded billable volume.
    fn create_volume<'a>(
        &'a self,
        request: &'a VolumeRequest,
        ledger: &'a ResourceLedger,
    ) -> BackendFuture<'a, VolumeHandle, Self::Error>;
}

#[cfg(test)]
mod tests {
    //! Unit tests for volume ownership recording.

    use super::*;
    use crate::ownership::{AllocationScope, ResourceKind, StorageFamily};

    #[test]
    fn record_owned_marks_the_volume_as_owned_with_its_storage_family() {
        let ledger = ResourceLedger::in_memory(AllocationScope::new("zone", "proj"));
        VolumeHandle::new("vol-1", "zone")
            .record_owned(&ledger)
            .expect("the in-memory ledger records the volume");

        let entry = ledger
            .find(ResourceKind::InstanceVolume, "vol-1")
            .expect("the volume must be recorded");
        assert_eq!(entry.disposition, Disposition::Owned);
        assert_eq!(
            entry.resource.storage_family(),
            Some(StorageFamily::Instance),
            "cleanup must know which API owns the volume"
        );
    }
}
