//! Volume lifecycle abstractions for persistent cache storage.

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

/// Backend operations required for volume management.
pub trait VolumeBackend: Backend {
    /// Creates a new volume and returns its handle.
    ///
    /// The volume is recorded in `ledger` as `Owned` before this call returns,
    /// including when a later step of the caller fails. Detaching a retained
    /// volume is part of [`Backend::cleanup`], not a separate operation.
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
