//! In-memory fake of the expiry-sweep provider port.
//!
//! Tests script one sweep's provider state without HTTP: listings, single
//! reads, listing failures, and the report cleanup should return. The fake
//! produces the same [`SweepError`] values the Scaleway adapter does, so
//! discovery, grouping, and fresh re-read rules run against it unchanged.

use std::{collections::HashMap, sync::Mutex};

use super::{
    super::lifecycle::{
        ListQuery,
        models::{BlockVolumeModel, PublicIpModel, ServerModel, VolumeModel},
    },
    port::{SweepError, SweepProvider, SweepResult},
};
use crate::{
    cleanup::{CleanupFailure, CleanupReport},
    ownership::{AllocationScope, ResourceLedger, ResourceRef, StorageFamily},
};

/// Scripted provider state for one expiry-sweep test.
#[derive(Default)]
pub(super) struct FakeSweepProvider {
    /// Servers returned by listing.
    pub(super) servers: Vec<ServerModel>,
    /// Instances API volumes returned by listing.
    pub(super) instance_volumes: Vec<VolumeModel>,
    /// Block Storage volumes returned by listing.
    pub(super) block_volumes: Vec<BlockVolumeModel>,
    /// Public IPs returned by listing.
    pub(super) ips: Vec<PublicIpModel>,
    /// Server re-reads keyed by identifier.
    pub(super) server_reads: HashMap<String, (ServerModel, HashMap<String, VolumeModel>)>,
    /// Block volume re-reads keyed by identifier.
    pub(super) block_volume_reads: HashMap<String, BlockVolumeModel>,
    /// Instance volume re-reads keyed by identifier.
    pub(super) instance_volume_reads: HashMap<String, VolumeModel>,
    /// Public IP re-reads keyed by identifier.
    pub(super) ip_reads: HashMap<String, PublicIpModel>,
    /// Listing failures keyed by family label (`servers`, `instance volumes`,
    /// `block volumes`, `public IPs`).
    pub(super) listing_failures: HashMap<String, String>,
    /// Ledgers handed to `cleanup_ledger`, in call order.
    pub(super) cleaned_ledgers: Mutex<Vec<ResourceLedger>>,
}

impl FakeSweepProvider {
    /// Creates a fake with no scripted state.
    pub(super) fn new() -> Self { Self::default() }

    /// Returns a snapshot of the ledgers cleanup received.
    pub(super) fn cleaned(&self) -> Vec<ResourceLedger> {
        self.cleaned_ledgers
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// Produces a listing result, honouring a scripted failure.
    fn list<T>(&self, label: &str, items: Vec<T>) -> SweepResult<Vec<T>> {
        self.listing_failures.get(label).map_or(Ok(items), |error| {
            if error == "not found" {
                Err(SweepError::NotFound)
            } else {
                Err(SweepError::Provider(error.clone()))
            }
        })
    }
}

impl SweepProvider for FakeSweepProvider {
    async fn list_servers(&self, _query: ListQuery<'_>) -> SweepResult<Vec<ServerModel>> {
        std::future::ready(()).await;
        self.list("servers", self.servers.clone())
    }

    async fn list_instance_volumes(&self, _query: ListQuery<'_>) -> SweepResult<Vec<VolumeModel>> {
        std::future::ready(()).await;
        self.list("instance volumes", self.instance_volumes.clone())
    }

    async fn list_block_volumes(
        &self,
        _query: ListQuery<'_>,
    ) -> SweepResult<Vec<BlockVolumeModel>> {
        std::future::ready(()).await;
        self.list("block volumes", self.block_volumes.clone())
    }

    async fn list_ips(&self, _zone: &str, _project_id: &str) -> SweepResult<Vec<PublicIpModel>> {
        std::future::ready(()).await;
        self.list("public IPs", self.ips.clone())
    }

    async fn get_server_for_teardown(
        &self,
        resource: &ResourceRef,
        _project: &str,
    ) -> SweepResult<(ServerModel, HashMap<String, VolumeModel>)> {
        std::future::ready(()).await;
        self.server_reads
            .get(resource.id())
            .cloned()
            .ok_or(SweepError::NotFound)
    }

    async fn get_block_volume(&self, resource: &ResourceRef) -> SweepResult<BlockVolumeModel> {
        std::future::ready(()).await;
        self.block_volume_reads
            .get(resource.id())
            .cloned()
            .ok_or(SweepError::NotFound)
    }

    async fn get_instance_volume(&self, resource: &ResourceRef) -> SweepResult<VolumeModel> {
        std::future::ready(()).await;
        self.instance_volume_reads
            .get(resource.id())
            .cloned()
            .ok_or(SweepError::NotFound)
    }

    async fn get_ip(&self, resource: &ResourceRef) -> SweepResult<PublicIpModel> {
        std::future::ready(()).await;
        self.ip_reads
            .get(resource.id())
            .cloned()
            .ok_or(SweepError::NotFound)
    }

    async fn resolve_storage_family(
        &self,
        _scope: &AllocationScope,
        volume_id: &str,
    ) -> Result<StorageFamily, String> {
        std::future::ready(()).await;
        if self.block_volume_reads.contains_key(volume_id) {
            Ok(StorageFamily::Block)
        } else {
            Ok(StorageFamily::Instance)
        }
    }

    async fn tag_ip(&self, _resource: &ResourceRef, _tags: &[String]) -> SweepResult<()> {
        std::future::ready(()).await;
        Ok(())
    }

    async fn tag_block_volume(&self, _resource: &ResourceRef, _tags: &[String]) -> SweepResult<()> {
        std::future::ready(()).await;
        Ok(())
    }

    async fn tag_instance_volume(
        &self,
        _resource: &ResourceRef,
        _tags: &[String],
    ) -> SweepResult<()> {
        std::future::ready(()).await;
        Ok(())
    }

    async fn cleanup_ledger(
        &self,
        ledger: &ResourceLedger,
    ) -> Result<CleanupReport, CleanupFailure> {
        std::future::ready(()).await;
        self.cleaned_ledgers
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(ledger.clone());
        let report = CleanupReport {
            removed: ledger
                .entries()
                .into_iter()
                .filter(crate::LedgerEntry::is_deletable)
                .map(|entry| entry.resource)
                .collect(),
            preserved: ledger
                .entries()
                .into_iter()
                .filter(|entry| !entry.is_deletable())
                .map(|entry| entry.resource)
                .collect(),
            warnings: Vec::new(),
        };
        Ok(report)
    }
}
