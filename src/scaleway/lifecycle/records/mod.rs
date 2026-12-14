//! Recording provider allocations, classifying unrecorded attachments, and
//! resolving the API family of a configured cache volume.
//!
//! Creation records everything the provider created with the server as owned.
//! Cleanup refreshes the server first and marks anything the ledger has never
//! seen as borrowed, so an attachment mriya did not create is detached and
//! preserved rather than deleted.

pub(in crate::scaleway) mod unrecorded;

use thiserror::Error;
pub(in crate::scaleway) use unrecorded::{classify_unrecorded, is_confirmed_owned};

use super::{
    create::{CreatedServer, CreatedVolume, reported_volume_type},
    models::{ServerModel, VolumeModel},
};
use crate::{
    boot_volume::BootVolumeType,
    ownership::{
        Disposition,
        LedgerError,
        LedgerPersistError,
        ResourceKind,
        ResourceLedger,
        ResourceRef,
        StorageFamily,
    },
    scaleway::{ScalewayBackend, ScalewayBackendError},
};

/// Why recording a created server's allocation could not be completed.
#[derive(Debug, Error)]
pub(in crate::scaleway) enum RecordCreateError {
    /// The journal could not persist the allocation.
    #[error(transparent)]
    Persist(#[from] LedgerError),
    /// The root volume's storage family could not be resolved, so the volume
    /// cannot be recorded under the API that owns it.
    #[error("root volume {volume_id} storage family could not be resolved: {reason}")]
    UnresolvedRootFamily {
        /// Identifier of the root volume that could not be placed.
        volume_id: String,
        /// Why the family lookup could not decide.
        reason: String,
    },
}

impl ScalewayBackend {
    /// Records a configured cache volume as retained before it is attached.
    ///
    /// A volume the ledger already knows keeps its disposition: `mriya init`
    /// records its new volume as owned so a failure before formatting still
    /// deletes it. A volume the caller only borrowed from configuration is
    /// recorded with `family`, which the caller must have proven from the
    /// provider: an identifier belongs to exactly one API family, and cleanup
    /// can only detach and verify it through that family. When the ledger
    /// already knows the volume, the family it recorded is returned so the
    /// caller can check it against the provider's answer before attaching.
    ///
    /// # Errors
    ///
    /// Returns the journal failure that prevented the record from being made
    /// durable.
    pub(in crate::scaleway) fn record_configured_cache(
        volume_id: &str,
        zone: &str,
        family: StorageFamily,
        ledger: &ResourceLedger,
    ) -> Result<StorageFamily, LedgerPersistError> {
        if let Some(entry) = ledger
            .find(ResourceKind::InstanceVolume, volume_id)
            .or_else(|| ledger.find(ResourceKind::BlockVolume, volume_id))
        {
            return Ok(match entry.resource.kind() {
                ResourceKind::BlockVolume => StorageFamily::Block,
                _ => StorageFamily::Instance,
            });
        }

        let kind = match family {
            StorageFamily::Block => ResourceKind::BlockVolume,
            StorageFamily::Instance => ResourceKind::InstanceVolume,
        };
        ledger
            .record_durable(
                ResourceRef::new(kind, volume_id, zone).with_storage_family(family),
                Disposition::Retained,
            )
            .map_err(|error| LedgerPersistError::new(error.to_string()))?;
        Ok(family)
    }
}

/// Builds the reference recorded for `volume` in `zone`.
///
/// The zone comes from the ledger scope rather than the volume object, because
/// some provider responses omit it and a reference without a zone cannot be
/// checked or deleted.
pub(in crate::scaleway) fn volume_ref(volume: &VolumeModel, zone: &str) -> ResourceRef {
    match volume.storage_family() {
        StorageFamily::Block => ResourceRef::block_volume(&volume.id, zone),
        StorageFamily::Instance => ResourceRef::instance_volume(&volume.id, zone),
    }
}

impl ScalewayBackend {
    /// Records everything a create response reports as owned.
    ///
    /// This runs as soon as the server exists, before user-data, cache
    /// attachment, or power-on can fail, so a crash at any later point leaves a
    /// journal that names the server, its root volume, and its routed address.
    /// The whole allocation is upserted and persisted in one snapshot, so a
    /// journal write failure still leaves every identifier in memory.
    ///
    /// The root volume's family decides which API must later delete it. It comes
    /// from the type the response reports; when that is missing or unrecognized,
    /// the Block Storage API is asked, and an identifier it does not know belongs
    /// to the Instances API. When neither answers, the server and address are
    /// still recorded and the caller reports the root as unresolved rather than
    /// guessing an API that may not own it.
    ///
    /// # Errors
    ///
    /// Returns [`RecordCreateError::Persist`] when the single journal write fails,
    /// after marking the outcome unknown, or
    /// [`RecordCreateError::UnresolvedRootFamily`] when the root volume cannot be
    /// placed under either API.
    pub(in crate::scaleway) async fn record_created_server(
        &self,
        server: &CreatedServer,
        ledger: &ResourceLedger,
    ) -> Result<(), RecordCreateError> {
        let zone = ledger.scope().zone;
        let mut entries = vec![(ResourceRef::server(&server.id, &zone), Disposition::Owned)];
        let mut root_failure = None;
        if let Ok(Some((_index, volume))) = server.boot_volume()
            && !volume.id.trim().is_empty()
        {
            match self.root_storage_family(&zone, &volume).await {
                Ok(family) => entries.push((
                    ResourceRef::new(root_kind(family), volume.id.as_str(), &zone)
                        .with_storage_family(family),
                    Disposition::Owned,
                )),
                Err(reason) => root_failure = Some((volume.id.clone(), reason)),
            }
        }
        if let Some(ip) = server.public_ip.as_ref()
            && let Some(id) = ip.id.as_deref()
        {
            // The create requested a routed dynamic address, so a dynamic address
            // the response reports was allocated for this run. A statically
            // reported address is preserved exactly as classify_unrecorded would.
            let is_dynamic = ip.dynamic.unwrap_or(true);
            entries.push((
                ResourceRef::public_ip(id, &zone, is_dynamic),
                ip_disposition(is_dynamic),
            ));
        }
        ledger.record_all_durable(entries).map_err(|error| {
            // The marker keeps recovery looking for the tag; a failed second
            // write is a warning beside the primary failure.
            ledger.mark_outcome_unknown_tolerant();
            RecordCreateError::Persist(error)
        })?;
        root_failure.map_or(Ok(()), |(volume_id, reason)| {
            Err(RecordCreateError::UnresolvedRootFamily { volume_id, reason })
        })
    }
}

/// Returns the resource kind that owns a volume of `family`.
const fn root_kind(family: StorageFamily) -> ResourceKind {
    match family {
        StorageFamily::Block => ResourceKind::BlockVolume,
        StorageFamily::Instance => ResourceKind::InstanceVolume,
    }
}

/// Returns the disposition of a created address from its allocation mode.
const fn ip_disposition(is_dynamic: bool) -> Disposition {
    if is_dynamic {
        Disposition::Owned
    } else {
        Disposition::Borrowed
    }
}

impl ScalewayBackend {
    /// Resolves the storage family of a create response's root volume.
    ///
    /// A reported type is authoritative. Without one the Block Storage API is
    /// asked: a volume it returns is a Block Storage volume, and a 404 means
    /// the identifier belongs to the Instances API. Any other failure is
    /// propagated so the caller can keep the allocation unresolved instead of
    /// guessing the API.
    async fn root_storage_family(
        &self,
        zone: &str,
        volume: &CreatedVolume,
    ) -> Result<StorageFamily, String> {
        match reported_volume_type(volume) {
            Some(BootVolumeType::Sbs) => Ok(StorageFamily::Block),
            Some(BootVolumeType::Local) => Ok(StorageFamily::Instance),
            None => self
                .resolve_storage_family(zone, &volume.id)
                .await
                .map_err(|error| error.to_string()),
        }
    }

    /// Decides whether `volume_id` belongs to the Block Storage or Instances API.
    ///
    /// The Block Storage API owns a different identifier namespace, so a
    /// successful read names an SBS volume and a definite 404 names an Instances
    /// API volume. A transport failure or denial decides nothing and is returned
    /// to the caller.
    ///
    /// # Errors
    ///
    /// Returns the provider failure when the Block Storage read cannot decide, and
    /// a provider error when the read returns a different identifier.
    ///
    /// # Examples
    ///
    /// ```ignore
    /// // A volume the Block Storage API knows is a Block volume; a 404 means the
    /// // identifier belongs to the Instances API.
    /// let family = backend.resolve_storage_family("fr-par-1", "vol-1").await?;
    /// assert_eq!(family, StorageFamily::Block);
    /// ```
    pub(in crate::scaleway) async fn resolve_storage_family(
        &self,
        zone: &str,
        volume_id: &str,
    ) -> Result<StorageFamily, ScalewayBackendError> {
        let resource = ResourceRef::block_volume(volume_id, zone);
        match self.get_block_volume(&resource).await {
            Ok(volume) if volume.id == volume_id => Ok(StorageFamily::Block),
            Ok(volume) => Err(ScalewayBackendError::Provider {
                message: format!(
                    "block volume read returned {actual}, but {volume_id} was requested",
                    actual = volume.id
                ),
            }),
            Err(ScalewayBackendError::NotFound { .. }) => Ok(StorageFamily::Instance),
            Err(error) => Err(error),
        }
    }
}

/// Builds the entries a server creation records.
///
/// The server and its root volume are billable resources of this run. A static
/// IP is recorded as `Borrowed`; known entries keep their disposition.
pub(in crate::scaleway) fn server_creation_entries(
    server: &ServerModel,
    ledger: &ResourceLedger,
) -> Vec<(ResourceRef, Disposition)> {
    let zone = ledger.scope().zone;
    let mut entries = vec![(ResourceRef::server(&server.id, &zone), Disposition::Owned)];
    if let Some(root) = server.root_volume() {
        entries.push((volume_ref(root, &zone), Disposition::Owned));
    }
    for ip in server.ip_allocations() {
        if ledger.find(ResourceKind::PublicIp, &ip.id).is_some() {
            continue;
        }
        entries.push((
            ResourceRef::public_ip(&ip.id, &zone, ip.dynamic),
            ip_disposition(ip.dynamic),
        ));
    }
    entries
}

/// Records everything a server was created with as owned.
///
/// The whole allocation is upserted and persisted in one snapshot, so a
/// journal write failure still leaves every identifier in memory while
/// reporting that none of the batch reached the journal.
///
/// # Errors
///
/// Returns [`LedgerPersistError`] when the single journal write fails; every
/// entry upserted stays in memory for this process.
pub(in crate::scaleway) fn record_server_creation(
    server: &ServerModel,
    ledger: &ResourceLedger,
) -> Result<(), LedgerPersistError> {
    ledger
        .record_all_durable(server_creation_entries(server, ledger))
        .map_err(|error| LedgerPersistError::new(error.to_string()))
}
