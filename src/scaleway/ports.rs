//! Purpose-shaped ports over the Scaleway provider operations.
//!
//! Cleanup, allocation recording and create reconciliation depend on these
//! narrow capabilities instead of the whole backend service object. Production
//! supplies [`ScalewayBackend`]; the traits keep those workflows testable
//! without HTTP and stop new lifecycle modules from growing the backend's
//! inherent method surface.

use std::collections::HashMap;

use super::{
    ScalewayBackend,
    ScalewayBackendError,
    lifecycle::{
        CreatedServer,
        InstanceSnapshot,
        models::{BlockVolumeModel, Presence, PublicIpModel, ServerModel, VolumeModel},
    },
};
use crate::{
    backend::InstanceHandle,
    ownership::{AllocationScope, AllocationTag, ResourceLedger, ResourceRef},
};

/// Provider reads, presence checks and bounded waits used by workflows.
pub(in crate::scaleway) trait ProviderReads: Sync {
    /// Classifies whether a server still exists.
    async fn server_presence(
        &self,
        resource: &ResourceRef,
        project_id: &str,
    ) -> Result<Presence<ServerModel>, ScalewayBackendError>;

    /// Reads a server and its attachment map for teardown.
    async fn get_server_for_teardown(
        &self,
        resource: &ResourceRef,
        project: &str,
    ) -> Result<(ServerModel, HashMap<String, VolumeModel>), ScalewayBackendError>;

    /// Reads an instance into the create-response shape.
    async fn get_instance(
        &self,
        handle: &InstanceHandle,
    ) -> Result<CreatedServer, ScalewayBackendError>;

    /// Finds the server carrying `tag` in `scope` with one listing.
    async fn find_server_by_tag(
        &self,
        tag: &AllocationTag,
        scope: &AllocationScope,
    ) -> Result<Option<ServerModel>, ScalewayBackendError>;

    /// Polls by tag for the server an unresolved create may have produced.
    async fn reconcile_server(
        &self,
        tag: &AllocationTag,
        scope: &AllocationScope,
    ) -> Result<Option<ServerModel>, ScalewayBackendError>;

    /// Finds a server by the exact production run tag for a stopped create.
    ///
    /// The default reports no match so existing test doubles keep their
    /// behaviour; the Scaleway adapter lists by the exact run tag.
    async fn reconcile_server_by_identity(
        &self,
        identity: &crate::scaleway::RunIdentity,
        scope: &AllocationScope,
    ) -> Result<Option<ServerModel>, ScalewayBackendError> {
        let _ = (identity, scope);
        Ok(None)
    }

    /// Reports whether the installed run control recorded a stop.
    fn is_run_stopped(&self) -> bool { false }

    /// Polls by tag for a volume an unresolved create may have produced.
    async fn reconcile_volume(
        &self,
        tag: &AllocationTag,
        scope: &AllocationScope,
    ) -> Result<Option<VolumeModel>, ScalewayBackendError>;

    /// Classifies whether a public IP still exists.
    async fn ip_presence(
        &self,
        resource: &ResourceRef,
        project_id: &str,
    ) -> Result<Presence<PublicIpModel>, ScalewayBackendError>;

    /// Classifies whether a Block Storage volume still exists.
    async fn block_volume_presence(
        &self,
        resource: &ResourceRef,
        project_id: &str,
    ) -> Result<Presence<BlockVolumeModel>, ScalewayBackendError>;

    /// Classifies whether an Instances API volume still exists.
    async fn instance_volume_presence(
        &self,
        resource: &ResourceRef,
        project_id: &str,
    ) -> Result<Presence<VolumeModel>, ScalewayBackendError>;

    /// Waits for a Block Storage volume to leave `in_use`.
    async fn wait_for_block_volume_idle(
        &self,
        resource: &ResourceRef,
    ) -> Result<(), ScalewayBackendError>;
}

/// Provider lifecycle notifications emitted when an allocation is uncertain.
pub(in crate::scaleway) trait ProviderEvents: Sync {
    /// Reports that an allocation outcome could not be settled.
    fn allocation_uncertain(&self, scope: &AllocationScope, detail: &str);

    /// Records a recovered resource for forced-exit diagnostics.
    ///
    /// Reconciliation reads stay pure; the command that adopts a reconciled
    /// resource announces it here so the run inventory names it.
    ///
    /// # Parameters
    ///
    /// - `kind`: short resource kind such as `instance` or `volume`.
    /// - `id`: provider identifier of the recovered resource.
    fn record_known_resource(&self, kind: &str, id: &str) { let _ = (kind, id); }
}

/// Provider mutations used by ownership-aware cleanup.
pub(in crate::scaleway) trait ProviderWrites: Sync {
    /// Deletes a server by reference.
    async fn delete_server(&self, resource: &ResourceRef) -> Result<(), ScalewayBackendError>;

    /// Releases a public IP by zone and identifier.
    async fn delete_ip(&self, zone: &str, ip_id: &str) -> Result<(), ScalewayBackendError>;

    /// Deletes a Block Storage volume by reference.
    async fn delete_block_volume(&self, resource: &ResourceRef)
    -> Result<(), ScalewayBackendError>;

    /// Deletes an Instances API volume by reference.
    async fn delete_instance_volume(
        &self,
        resource: &ResourceRef,
    ) -> Result<(), ScalewayBackendError>;

    /// Detaches every volume the ledger does not confirm as owned.
    async fn detach_volumes(
        &self,
        handle: &InstanceHandle,
        ledger: &ResourceLedger,
    ) -> Result<(), ScalewayBackendError>;

    /// Powers a server off when it is not already stopped.
    async fn power_off_if_needed(
        &self,
        zone: &str,
        snapshot: &InstanceSnapshot,
        project_id: &str,
    ) -> Result<(), ScalewayBackendError>;

    /// Tags owned volume `resource` with the installed production identity.
    ///
    /// Cleanup uses this so an owned root that never received its production
    /// tags during create carries them before its server may be deleted.
    /// Returns `Ok(())` when no production identity is installed.
    async fn tag_owned_volume(&self, resource: &ResourceRef) -> Result<(), ScalewayBackendError>;
}

impl ProviderReads for ScalewayBackend {
    async fn server_presence(
        &self,
        resource: &ResourceRef,
        project_id: &str,
    ) -> Result<Presence<ServerModel>, ScalewayBackendError> {
        Self::server_presence(self, resource, project_id).await
    }

    async fn get_server_for_teardown(
        &self,
        resource: &ResourceRef,
        project: &str,
    ) -> Result<(ServerModel, HashMap<String, VolumeModel>), ScalewayBackendError> {
        Self::get_server_for_teardown(self, resource, project).await
    }

    async fn get_instance(
        &self,
        handle: &InstanceHandle,
    ) -> Result<CreatedServer, ScalewayBackendError> {
        Self::get_instance(self, handle).await
    }

    async fn find_server_by_tag(
        &self,
        tag: &AllocationTag,
        scope: &AllocationScope,
    ) -> Result<Option<ServerModel>, ScalewayBackendError> {
        Self::find_server_by_tag(self, tag, scope).await
    }

    async fn reconcile_server(
        &self,
        tag: &AllocationTag,
        scope: &AllocationScope,
    ) -> Result<Option<ServerModel>, ScalewayBackendError> {
        Self::reconcile_server(self, tag, scope).await
    }

    async fn reconcile_server_by_identity(
        &self,
        identity: &crate::scaleway::RunIdentity,
        scope: &AllocationScope,
    ) -> Result<Option<ServerModel>, ScalewayBackendError> {
        self.find_server_by_identity(identity, scope).await
    }

    fn is_run_stopped(&self) -> bool { self.stopped_reason().is_some() }

    async fn reconcile_volume(
        &self,
        tag: &AllocationTag,
        scope: &AllocationScope,
    ) -> Result<Option<VolumeModel>, ScalewayBackendError> {
        Self::reconcile_volume(self, tag, scope).await
    }

    async fn ip_presence(
        &self,
        resource: &ResourceRef,
        project_id: &str,
    ) -> Result<Presence<PublicIpModel>, ScalewayBackendError> {
        Self::ip_presence(self, resource, project_id).await
    }

    async fn block_volume_presence(
        &self,
        resource: &ResourceRef,
        project_id: &str,
    ) -> Result<Presence<BlockVolumeModel>, ScalewayBackendError> {
        Self::block_volume_presence(self, resource, project_id).await
    }

    async fn instance_volume_presence(
        &self,
        resource: &ResourceRef,
        project_id: &str,
    ) -> Result<Presence<VolumeModel>, ScalewayBackendError> {
        Self::instance_volume_presence(self, resource, project_id).await
    }

    async fn wait_for_block_volume_idle(
        &self,
        resource: &ResourceRef,
    ) -> Result<(), ScalewayBackendError> {
        Self::wait_for_block_volume_idle(self, resource).await
    }
}

impl ProviderEvents for ScalewayBackend {
    fn allocation_uncertain(&self, scope: &AllocationScope, detail: &str) {
        self.report_allocation_uncertain(scope, detail);
    }

    fn record_known_resource(&self, kind: &str, id: &str) { self.record_resource(kind, id); }
}

impl ProviderWrites for ScalewayBackend {
    async fn delete_server(&self, resource: &ResourceRef) -> Result<(), ScalewayBackendError> {
        Self::delete_server(self, resource).await
    }

    async fn delete_ip(&self, zone: &str, ip_id: &str) -> Result<(), ScalewayBackendError> {
        Self::delete_ip(self, zone, ip_id).await
    }

    async fn delete_block_volume(
        &self,
        resource: &ResourceRef,
    ) -> Result<(), ScalewayBackendError> {
        Self::delete_block_volume(self, resource).await
    }

    async fn delete_instance_volume(
        &self,
        resource: &ResourceRef,
    ) -> Result<(), ScalewayBackendError> {
        Self::delete_instance_volume(self, resource).await
    }

    async fn detach_volumes(
        &self,
        handle: &InstanceHandle,
        ledger: &ResourceLedger,
    ) -> Result<(), ScalewayBackendError> {
        Self::detach_volumes(self, handle, ledger).await
    }

    async fn power_off_if_needed(
        &self,
        zone: &str,
        snapshot: &InstanceSnapshot,
        project_id: &str,
    ) -> Result<(), ScalewayBackendError> {
        Self::power_off_if_needed(self, zone, snapshot, project_id).await
    }

    async fn tag_owned_volume(&self, resource: &ResourceRef) -> Result<(), ScalewayBackendError> {
        let Some(identity) = self.run_identity() else {
            return Ok(());
        };
        let tags = identity.tags();
        let zone = resource.zone();
        let id = resource.id();
        match resource.storage_family().or_else(|| {
            Some(match resource.kind() {
                crate::ownership::ResourceKind::BlockVolume => {
                    crate::ownership::StorageFamily::Block
                }
                crate::ownership::ResourceKind::InstanceVolume => {
                    crate::ownership::StorageFamily::Instance
                }
                _ => return None,
            })
        }) {
            Some(crate::ownership::StorageFamily::Block) => {
                self.tag_block_volume(zone, id, &tags).await
            }
            Some(crate::ownership::StorageFamily::Instance) => {
                self.tag_instance_volume(zone, id, &tags).await
            }
            None => Ok(()),
        }
    }
}
