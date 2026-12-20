//! Recording provider allocations, classifying unrecorded attachments, and
//! resolving the API family of a configured cache volume.
//!
//! Creation records everything the provider created with the server as owned.
//! Cleanup refreshes the server first and marks anything the ledger has never
//! seen as borrowed, so an attachment mriya did not create is detached and
//! preserved rather than deleted.

pub(in crate::scaleway) mod persist;
pub(in crate::scaleway) mod unrecorded;

pub(in crate::scaleway) use persist::{CreatedRoot, persist_created_server};
use thiserror::Error;
pub(in crate::scaleway) use unrecorded::{
    ClassifyError,
    classify_unrecorded,
    is_confirmed_owned,
    record_unrecorded,
};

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
/// The provider query is kept here so the caller performs it explicitly;
/// persistence runs separately through [`persist_created_server`], which
/// makes no provider request. An unresolved family is returned as data
/// rather than an error so the persistence step can still record the
/// server, its address, and the reported root identifier before reporting
/// the unresolved root.
pub(in crate::scaleway) async fn created_root<R: ProviderReads>(
    reads: &R,
    zone: &str,
    server: &CreatedServer,
) -> CreatedRoot {
    if !server.from_create_response {
        return CreatedRoot::Unverified;
    }
    let Ok(Some((_index, volume))) = server.boot_volume() else {
        return CreatedRoot::Absent;
    };
    if volume.id.trim().is_empty() {
        return CreatedRoot::Absent;
    }
    match root_storage_family(reads, zone, &volume).await {
        Ok(family) => CreatedRoot::Resolved {
            volume_id: volume.id.clone(),
            family,
        },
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
/// A reported type is authoritative. Without one the Block Storage API is
/// asked: a volume it returns is a Block Storage volume, and a 404 means
/// the identifier belongs to the Instances API. Any other failure is
/// propagated so the caller can keep the allocation unresolved instead of
/// guessing the API.
async fn root_storage_family<R: ProviderReads>(
    reads: &R,
    zone: &str,
    volume: &CreatedVolume,
) -> Result<StorageFamily, String> {
    match reported_volume_type(volume) {
        Some(BootVolumeType::Sbs) => Ok(StorageFamily::Block),
        Some(BootVolumeType::Local) => Ok(StorageFamily::Instance),
        None => resolve_storage_family(reads, zone, &volume.id)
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
pub(in crate::scaleway) async fn resolve_storage_family<R: ProviderReads>(
    reads: &R,
    zone: &str,
    volume_id: &str,
) -> Result<StorageFamily, ScalewayBackendError> {
    let resource = ResourceRef::block_volume(volume_id, zone);
    match reads.get_block_volume(&resource).await {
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
    zone: &str,
    volume: &VolumeModel,
) -> Result<StorageFamily, String> {
    if volume.volume_type.trim().is_empty() {
        return resolve_storage_family(reads, zone, &volume.id)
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
/// root identifier would lose the original evidence. The server's existing
/// disposition and recorded root identifier are preserved; the root volume is
/// classified from that evidence during cleanup.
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
        .record_creation_durable(entries, None)
        .map_err(|error| ClassifyError::Persist(LedgerPersistError::new(error.to_string())))
}
