//! Recording provider allocations, classifying unrecorded attachments, and
//! resolving the API family of a configured cache volume.
//!
//! Creation records everything the provider created with the server as owned.
//! Cleanup refreshes the server first and marks anything the ledger has never
//! seen as borrowed, so an attachment mriya did not create is detached and
//! preserved rather than deleted.

pub(in crate::scaleway) mod persist;
pub(in crate::scaleway) mod unrecorded;

pub(in crate::scaleway) use persist::{
    CreatedRoot,
    persist_created_server,
    persist_recovered_server,
    record_created_root,
};
use thiserror::Error;
pub(in crate::scaleway) use unrecorded::{
    ClassifyError,
    classify_unrecorded,
    is_confirmed_owned,
    record_unrecorded,
};

use super::{
    cache_family::{resolve_cache_family, resolve_family_or_absence},
    create::{CreatedServer, CreatedVolume, reported_volume_type},
    models::{ServerModel, VolumeModel},
};
use crate::{
    boot_volume::BootVolumeType,
    ownership::{
        AllocationScope,
        Disposition,
        LedgerError,
        LedgerPersistError,
        ResourceKind,
        ResourceLedger,
        ResourceRef,
        StorageFamily,
        classify_unrecorded_ip,
    },
    scaleway::{ScalewayBackendError, ports::ProviderReads},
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
    /// The create-time root volume could not be proven, so the allocation
    /// cannot settle or delete its server.
    #[error("the create-time root volume could not be proven: {reason}")]
    UnprovenRoot {
        /// Why no create-time root could be established.
        reason: String,
    },
}

/// Records a configured cache volume as retained before it is attached.
///
/// A volume the ledger already knows keeps its disposition: `mriya init`
/// records its new volume as owned so a failure before formatting still
/// deletes it. A volume the caller only borrowed from configuration is
/// recorded with `family`, which the caller must have proven from the
/// provider: an identifier belongs to exactly one API family, and cleanup
/// can only detach and verify it through that family. When the ledger
/// already knows the volume, the family it recorded is returned so the
/// caller can check it against the provider's answer before attaching; a
/// memory-only entry left by a failed write is persisted again before the
/// attachment may proceed.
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
        if ledger.durable_volume(volume_id).as_ref() != Some(&entry) {
            ledger
                .record_durable(entry.resource.clone(), entry.disposition)
                .map_err(|error| LedgerPersistError::new(error.to_string()))?;
        }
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

/// Builds the reference recorded for `volume` in `zone`.
///
/// The zone comes from the ledger scope rather than the volume object, because
/// some provider responses omit it and a reference without a zone cannot be
/// checked or deleted. The namespace follows the reported `volume_type`; a
/// response that omits it falls to the Instances namespace only because no
/// other fact is available here. A caller that records or acts on the volume
/// resolves the family first, because an omitted type does not prove the
/// Instances API owns it.
pub(in crate::scaleway) fn volume_ref(volume: &VolumeModel, zone: &str) -> ResourceRef {
    match volume.storage_family() {
        StorageFamily::Block => ResourceRef::block_volume(&volume.id, zone),
        StorageFamily::Instance => ResourceRef::instance_volume(&volume.id, zone),
    }
}

/// Returns the ledger entry recorded for `id` under either volume family.
///
/// The Instances and Block Storage APIs use different identifier namespaces,
/// so an identifier belongs to at most one family. A response that omits
/// `volume_type` cannot say which, and an entry recorded under the other family
/// still names the same provider volume; searching both keeps a recorded root
/// or cache from being mistaken for an unrecorded attachment.
pub(in crate::scaleway) fn recorded_volume(
    ledger: &ResourceLedger,
    id: &str,
) -> Option<crate::ownership::LedgerEntry> {
    ledger
        .find(ResourceKind::InstanceVolume, id)
        .or_else(|| ledger.find(ResourceKind::BlockVolume, id))
}

/// Resolves the root volume a create response reported.
///
/// The caller persists the server, its address, and any reported root
/// identifier first through [`persist_created_server`] or
/// [`persist_recovered_server`], so a cancellation or failure while this lookup
/// awaits cannot lose the create-time root evidence. This query runs separately
/// and its result is passed to [`record_created_root`]; an unresolved family is
/// returned as data rather than an error so the persistence step can report it
/// as unknown. A response that reported no usable root, or a server recovered
/// by tag rather than from the create response, yields
/// [`CreatedRoot::Unproven`] so it is never treated as having no root.
pub(in crate::scaleway) async fn created_root<R: ProviderReads>(
    reads: &R,
    scope: &AllocationScope,
    server: &CreatedServer,
) -> CreatedRoot {
    if !server.from_create_response {
        return CreatedRoot::Unproven {
            reason: String::from(
                "the server was recovered by tag, so its current attachment map is not \
                 create-time root evidence",
            ),
        };
    }
    let Some(volume) = server.reported_root_volume() else {
        return CreatedRoot::Unproven {
            reason: String::from("the create response reported no usable root volume"),
        };
    };
    match root_storage_family(reads, scope, &volume).await {
        Ok(Some(family)) => CreatedRoot::Resolved {
            volume_id: volume.id.clone(),
            family,
        },
        Ok(None) => CreatedRoot::Absent,
        Err(reason) => CreatedRoot::Unresolved {
            volume_id: volume.id.clone(),
            reason,
        },
    }
}

/// Returns the resource kind that owns a volume of `family`.
///
/// The family, not the attachment index, decides which API later reads or
/// deletes a volume, so a root and an additional attachment use this mapping
/// alike.
pub(super) const fn volume_kind(family: StorageFamily) -> ResourceKind {
    match family {
        StorageFamily::Block => ResourceKind::BlockVolume,
        StorageFamily::Instance => ResourceKind::InstanceVolume,
    }
}

/// Resolves the storage family of a create response's root volume.
///
/// A reported type is authoritative. Without one both identity-checked
/// presence reads decide: `Ok(None)` means they confirmed the reported volume
/// absent. A failed or contradictory presence read is propagated so the caller
/// keeps the allocation unresolved instead of guessing the API.
async fn root_storage_family<R: ProviderReads>(
    reads: &R,
    scope: &AllocationScope,
    volume: &CreatedVolume,
) -> Result<Option<StorageFamily>, String> {
    match reported_volume_type(volume) {
        Some(BootVolumeType::Sbs) => Ok(Some(StorageFamily::Block)),
        Some(BootVolumeType::Local) => Ok(Some(StorageFamily::Instance)),
        None => resolve_family_or_absence(reads, &volume.id, &scope.zone, &scope.project_id)
            .await
            .map_err(|error| error.to_string()),
    }
}

/// Decides whether `volume_id` belongs to the Block Storage or Instances API.
///
/// Both APIs are asked through identity- and scope-checked presence reads, so
/// a Block Storage 404 alone never places the volume in the Instances API. A
/// failure from either read decides nothing and is returned to the caller.
///
/// # Errors
///
/// Returns the provider failure when either presence read cannot decide, a
/// provider error when overlapping representations cannot prove one family,
/// and [`ScalewayBackendError::VolumeNotFound`] when both APIs confirmed the
/// volume absent.
///
/// # Examples
///
/// ```ignore
/// let scope = AllocationScope::new("fr-par-1", "proj-1");
/// let family = resolve_storage_family(&backend, &scope, "vol-1").await?;
/// assert_eq!(family, StorageFamily::Block);
/// ```
pub(in crate::scaleway) async fn resolve_storage_family<R: ProviderReads>(
    reads: &R,
    scope: &AllocationScope,
    volume_id: &str,
) -> Result<StorageFamily, ScalewayBackendError> {
    resolve_cache_family(reads, volume_id, &scope.zone, &scope.project_id).await
}

/// Resolves a refreshed attachment's storage family before it is recorded.
///
/// A reported `volume_type` is authoritative. Without one the Block
/// Storage API is asked, because an omitted type is not evidence that the
/// Instances API owns the volume. An unidentified volume is left
/// unresolved rather than defaulted to Instances.
///
/// # Returns
///
/// The storage family that owns `volume`, resolved from the reported type
/// or the Block Storage read.
///
/// # Errors
///
/// Returns the provider failure, rendered as a diagnostic, when the family
/// cannot be decided.
pub(in crate::scaleway) async fn volume_model_family<R: ProviderReads>(
    reads: &R,
    scope: &AllocationScope,
    volume: &VolumeModel,
) -> Result<StorageFamily, String> {
    if volume.volume_type.trim().is_empty() {
        return resolve_storage_family(reads, scope, &volume.id)
            .await
            .map_err(|error| error.to_string());
    }
    Ok(volume.storage_family())
}

/// Builds the entries a tag-reconciled server records.
///
/// The server and every public IP are entries; existing entries keep their
/// disposition. The server's attachment map is deliberately not used for
/// ownership: a tag proves the server was allocated for this run, but it cannot
/// prove the volume now in slot `"0"` is the create-time root. The root is left
/// to classification against the recorded create-time evidence.
fn reconciled_entries(
    server: &ServerModel,
    ledger: &ResourceLedger,
) -> Vec<(ResourceRef, Disposition)> {
    let zone = ledger.scope().zone;
    let mut entries = vec![(ResourceRef::server(&server.id, &zone), Disposition::Owned)];
    for ip in server.ip_allocations() {
        if ledger.find(ResourceKind::PublicIp, &ip.id).is_some() {
            continue;
        }
        entries.push((
            ResourceRef::public_ip(&ip.id, &zone, ip.dynamic),
            classify_unrecorded_ip(ip.dynamic, true),
        ));
    }
    entries
}

/// Records a server discovered by tag reconciliation and its public addresses.
///
/// Only the server and its addresses are recorded. The attachment map from a
/// later listing is not create-time root evidence: recording the volume in
/// slot `"0"` as owned would delete a replacement, and replacing an existing
/// root identifier would lose the original evidence. When no reported root
/// identifier is already recorded, the same snapshot marks the root unproven
/// so cleanup keeps the server instead of deleting it before its original root
/// is accounted for. The server's existing disposition and recorded root
/// identifier are preserved.
///
/// # Errors
///
/// Returns [`ClassifyError::Persist`] when the single journal write fails;
/// every entry upserted stays in memory for this process.
pub(in crate::scaleway) fn record_server_creation(
    server: &ServerModel,
    ledger: &ResourceLedger,
) -> Result<(), ClassifyError> {
    let entries = reconciled_entries(server, ledger);
    ledger
        .record_reconciled_creation_durable(entries)
        .map_err(|error| ClassifyError::Persist(LedgerPersistError::new(error.to_string())))
}
