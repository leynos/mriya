//! Root-volume resolution for create responses.
//!
//! Only the create response itself supplies create-time root evidence: it
//! reports the root it allocated, which is the strongest evidence for recording
//! and later deleting that volume. A refreshed attachment map or a server
//! recovered by tag is a later observation and never proves which volume the
//! original create allocated. Without a create-reported root the root remains
//! unproven so cleanup never deletes a server whose root cannot be accounted
//! for.

use super::CreatedRoot;
use crate::{
    boot_volume::BootVolumeType,
    ownership::{AllocationScope, StorageFamily},
    scaleway::{
        lifecycle::{
            cache_family::resolve_family_or_absence,
            create::{CreatedServer, CreatedVolume, reported_volume_type},
        },
        ports::ProviderReads,
    },
};

/// Resolves the root volume a create response reported.
///
/// The caller persists the server, its address, and any reported root
/// identifier first through [`super::persist_created_server`] or
/// [`super::persist_recovered_server`], so a cancellation or failure while this
/// lookup awaits cannot lose the create-time root evidence. This query runs
/// separately and its result is passed to [`super::record_created_root`]; an
/// unresolved family is returned as data rather than an error so the
/// persistence step can report it as unknown.
///
/// A response that reported no usable root, or a server recovered by tag
/// rather than read from the create response, yields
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
    resolve_reported_root(reads, scope, &volume).await
}

/// Resolves a root volume named directly by the create response.
async fn resolve_reported_root<R: ProviderReads>(
    reads: &R,
    scope: &AllocationScope,
    volume: &CreatedVolume,
) -> CreatedRoot {
    match root_storage_family(reads, scope, volume).await {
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
