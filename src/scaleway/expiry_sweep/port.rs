//! Provider port required by the production expiry sweep.
//!
//! The sweep is generic over this port rather than over a concrete backend.
//! Production implements it for [`ScalewayBackend`] at the bottom of this
//! module; tests supply an in-memory fake so discovery, grouping, conflict
//! blocking, fresh re-reads, and cleanup handoff run without HTTP.

use std::collections::HashMap;

use super::super::{
    ScalewayBackend,
    ScalewayBackendError,
    lifecycle::{
        ListQuery,
        models::{BlockVolumeModel, PublicIpModel, ServerModel, VolumeModel},
        records::resolve_storage_family,
    },
};
use crate::{
    cleanup::{CleanupFailure, CleanupReport},
    ownership::{AllocationScope, ResourceLedger, ResourceRef, StorageFamily},
};

/// Failure of one provider operation through the expiry-sweep port.
///
/// The sweep distinguishes absence (`NotFound`) from other failures; the
/// provider's message is rendered as text so the port carries no concrete
/// backend error type.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(in crate::scaleway) enum SweepError {
    /// The requested resource does not exist.
    NotFound,
    /// Any other provider failure.
    Provider(String),
}

impl std::fmt::Display for SweepError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotFound => formatter.write_str("not found"),
            Self::Provider(message) => formatter.write_str(message),
        }
    }
}

/// Maps a Scaleway provider error into the port error, preserving absence.
fn port_error(error: ScalewayBackendError) -> SweepError {
    match error {
        ScalewayBackendError::NotFound { .. } => SweepError::NotFound,
        other => SweepError::Provider(other.to_string()),
    }
}

/// Outcome of one sweep port operation.
pub(in crate::scaleway) type SweepResult<T> = Result<T, SweepError>;

/// Provider operations the production expiry sweep needs.
///
/// Implementations list resources for discovery, re-read each candidate
/// before acting, tag unattributed roots and dynamic addresses with the run's
/// production identity, and hand a verified ledger to the shared
/// ownership-aware cleanup.
pub(in crate::scaleway) trait SweepProvider: Sync {
    /// Lists servers in the query's zone and project.
    ///
    /// # Errors
    ///
    /// Returns the provider failure when the listing fails.
    async fn list_servers(&self, query: ListQuery<'_>) -> SweepResult<Vec<ServerModel>>;

    /// Lists Instances API volumes in the query's zone and project.
    ///
    /// # Errors
    ///
    /// Returns the provider failure when the listing fails.
    async fn list_instance_volumes(&self, query: ListQuery<'_>) -> SweepResult<Vec<VolumeModel>>;

    /// Lists Block Storage volumes in the query's zone and project.
    ///
    /// # Errors
    ///
    /// Returns the provider failure when the listing fails.
    async fn list_block_volumes(&self, query: ListQuery<'_>) -> SweepResult<Vec<BlockVolumeModel>>;

    /// Lists public IPs in `zone` for `project_id`.
    ///
    /// # Errors
    ///
    /// Returns the provider failure when the listing fails.
    async fn list_ips(&self, zone: &str, project_id: &str) -> SweepResult<Vec<PublicIpModel>>;

    /// Reads a server and its attachment map for teardown.
    ///
    /// # Errors
    ///
    /// Returns [`SweepError::NotFound`] when the server is gone.
    async fn get_server_for_teardown(
        &self,
        resource: &ResourceRef,
        project: &str,
    ) -> SweepResult<(ServerModel, HashMap<String, VolumeModel>)>;

    /// Reads one Block Storage volume.
    ///
    /// # Errors
    ///
    /// Returns [`SweepError::NotFound`] when the volume is gone.
    async fn get_block_volume(&self, resource: &ResourceRef) -> SweepResult<BlockVolumeModel>;

    /// Reads one Instances API volume.
    ///
    /// # Errors
    ///
    /// Returns [`SweepError::NotFound`] when the volume is gone.
    async fn get_instance_volume(&self, resource: &ResourceRef) -> SweepResult<VolumeModel>;

    /// Reads one public IP.
    ///
    /// # Errors
    ///
    /// Returns [`SweepError::NotFound`] when the address is gone.
    async fn get_ip(&self, resource: &ResourceRef) -> SweepResult<PublicIpModel>;

    /// Resolves a volume's storage family without guessing.
    ///
    /// # Errors
    ///
    /// Returns a diagnostic when the family cannot be determined.
    async fn resolve_storage_family(
        &self,
        scope: &AllocationScope,
        volume_id: &str,
    ) -> Result<StorageFamily, String>;

    /// Tags a dynamic public IP with `tags`.
    ///
    /// # Errors
    ///
    /// Returns the provider failure when the tag is refused.
    async fn tag_ip(&self, resource: &ResourceRef, tags: &[String]) -> SweepResult<()>;

    /// Tags a Block Storage volume with `tags`.
    ///
    /// # Errors
    ///
    /// Returns the provider failure when the tag is refused.
    async fn tag_block_volume(&self, resource: &ResourceRef, tags: &[String]) -> SweepResult<()>;

    /// Tags an Instances API volume with `tags`.
    ///
    /// # Errors
    ///
    /// Returns the provider failure when the tag is refused.
    async fn tag_instance_volume(&self, resource: &ResourceRef, tags: &[String])
    -> SweepResult<()>;

    /// Runs the shared ownership-aware cleanup for one verified ledger.
    ///
    /// # Errors
    ///
    /// Returns [`CleanupFailure`] naming residual resources and causes.
    async fn cleanup_ledger(
        &self,
        ledger: &ResourceLedger,
    ) -> Result<CleanupReport, CleanupFailure>;
}

impl SweepProvider for ScalewayBackend {
    async fn list_servers(&self, query: ListQuery<'_>) -> SweepResult<Vec<ServerModel>> {
        self.list_servers(query).await.map_err(port_error)
    }

    async fn list_instance_volumes(&self, query: ListQuery<'_>) -> SweepResult<Vec<VolumeModel>> {
        self.list_instance_volumes(query).await.map_err(port_error)
    }

    async fn list_block_volumes(&self, query: ListQuery<'_>) -> SweepResult<Vec<BlockVolumeModel>> {
        self.list_block_volumes(query).await.map_err(port_error)
    }

    async fn list_ips(&self, zone: &str, project_id: &str) -> SweepResult<Vec<PublicIpModel>> {
        self.list_ips(zone, project_id).await.map_err(port_error)
    }

    async fn get_server_for_teardown(
        &self,
        resource: &ResourceRef,
        project: &str,
    ) -> SweepResult<(ServerModel, HashMap<String, VolumeModel>)> {
        Self::get_server_for_teardown(self, resource, project)
            .await
            .map_err(port_error)
    }

    async fn get_block_volume(&self, resource: &ResourceRef) -> SweepResult<BlockVolumeModel> {
        self.get_block_volume(resource).await.map_err(port_error)
    }

    async fn get_instance_volume(&self, resource: &ResourceRef) -> SweepResult<VolumeModel> {
        self.get_instance_volume(resource).await.map_err(port_error)
    }

    async fn get_ip(&self, resource: &ResourceRef) -> SweepResult<PublicIpModel> {
        self.get_ip(resource.zone(), resource.id())
            .await
            .map_err(port_error)
    }

    async fn resolve_storage_family(
        &self,
        scope: &AllocationScope,
        volume_id: &str,
    ) -> Result<StorageFamily, String> {
        resolve_storage_family(self, scope, volume_id)
            .await
            .map_err(|error| error.to_string())
    }

    async fn tag_ip(&self, resource: &ResourceRef, tags: &[String]) -> SweepResult<()> {
        self.tag_ip(resource.zone(), resource.id(), tags)
            .await
            .map_err(port_error)
    }

    async fn tag_block_volume(&self, resource: &ResourceRef, tags: &[String]) -> SweepResult<()> {
        self.tag_block_volume(resource.zone(), resource.id(), tags)
            .await
            .map_err(port_error)
    }

    async fn tag_instance_volume(
        &self,
        resource: &ResourceRef,
        tags: &[String],
    ) -> SweepResult<()> {
        self.tag_instance_volume(resource.zone(), resource.id(), tags)
            .await
            .map_err(port_error)
    }

    async fn cleanup_ledger(
        &self,
        ledger: &ResourceLedger,
    ) -> Result<CleanupReport, CleanupFailure> {
        super::super::cleanup::cleanup_ledger(self, ledger).await
    }
}
