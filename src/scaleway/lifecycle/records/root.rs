//! Root-volume resolution for create responses and tagged recoveries.
//!
//! A create response reports the root it allocated, which is the strongest
//! evidence for recording and later deleting that volume. When the response
//! never arrived, a production run may recover its server by exact run tag and
//! use the server's verified attachment relationship instead. Without either
//! proof the root stays unproven so cleanup never deletes a server whose root
//! cannot be accounted for.

use super::{CreatedRoot, resolve_storage_family};
use crate::{
    boot_volume::BootVolumeType,
    ownership::{AllocationScope, ResourceRef, StorageFamily},
    scaleway::{
        RunIdentity,
        lifecycle::{
            cache_family::resolve_family_or_absence,
            create::{CreatedServer, CreatedVolume, reported_volume_type},
            models::ServerModel,
        },
        ports::ProviderReads,
        run_identity::parse_production_tags,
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
/// When a production run recovers a server by its exact run tag, the create
/// response never arrived, so the current attachment map is the only evidence.
/// The re-read must still prove the server is the same identifier, stays in the
/// run's scope, and carries the exact production tag pair; only then is its
/// root recorded as owned and tagged by the caller before deletion. A response
/// that reported no usable root, or a recovered server without that proof,
/// yields [`CreatedRoot::Unproven`] so it is never treated as having no root.
pub(in crate::scaleway) async fn created_root<R: ProviderReads>(
    reads: &R,
    scope: &AllocationScope,
    server: &CreatedServer,
    identity: Option<&RunIdentity>,
) -> CreatedRoot {
    if let Some(volume) = server.reported_root_volume() {
        return resolve_reported_root(reads, scope, &volume).await;
    }
    if let Some(run_identity) = identity
        && server.has_production_identity(run_identity)
    {
        return recovered_tagged_root(reads, scope, server, run_identity).await;
    }
    if !server.from_create_response {
        return CreatedRoot::Unproven {
            reason: String::from(
                "the server was recovered by tag, so its current attachment map is not \
                 create-time root evidence",
            ),
        };
    }
    CreatedRoot::Unproven {
        reason: String::from("the create response reported no usable root volume"),
    }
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

/// Recovers the root of a server recovered by its exact production run tag.
///
/// The teardown read supplies a typed attachment map, so the root identifier
/// and its storage family come from a scoped provider response rather than
/// from a create body that never arrived. The caller records the root as owned
/// and tags it before deleting the server.
async fn recovered_tagged_root<R: ProviderReads>(
    reads: &R,
    scope: &AllocationScope,
    server: &CreatedServer,
    identity: &RunIdentity,
) -> CreatedRoot {
    let resource = ResourceRef::server(&server.id, &scope.zone);
    let (observed, attachments) = match reads
        .get_server_for_teardown(&resource, &scope.project_id)
        .await
    {
        Ok(found) => found,
        Err(error) => {
            return CreatedRoot::Unproven {
                reason: format!(
                    "the tagged server {id} attachments could not be read to recover its \
                     root: {error}",
                    id = server.id
                ),
            };
        }
    };
    if !recovered_server_matches(&observed, server, scope, identity) {
        return CreatedRoot::Unproven {
            reason: format!(
                "the re-read server {id} could not be verified as this run's tagged allocation",
                id = observed.id
            ),
        };
    }
    let Some(root) = attachments.get("0") else {
        return CreatedRoot::Unproven {
            reason: format!(
                "the tagged server {id} reported no root volume attachment",
                id = observed.id
            ),
        };
    };
    if root.id.trim().is_empty() {
        return CreatedRoot::Unproven {
            reason: format!(
                "the tagged server {id} reported a blank root volume identifier",
                id = observed.id
            ),
        };
    }
    let family = if root.volume_type.trim().is_empty() {
        match resolve_storage_family(reads, scope, &root.id).await {
            Ok(family) => family,
            Err(error) => {
                return CreatedRoot::Unresolved {
                    volume_id: root.id.clone(),
                    reason: format!(
                        "root volume {id} storage family could not be resolved: {error}",
                        id = root.id
                    ),
                };
            }
        }
    } else {
        root.storage_family()
    };
    CreatedRoot::Resolved {
        volume_id: root.id.clone(),
        family,
    }
}

/// Reports whether the re-read server is the same tagged allocation.
///
/// The identifier, scope, and exact production tag pair must all match the
/// server recovered by tag; any mismatch means the attachment map cannot be
/// trusted as this run's root evidence.
fn recovered_server_matches(
    observed: &ServerModel,
    server: &CreatedServer,
    scope: &AllocationScope,
    identity: &RunIdentity,
) -> bool {
    observed.id == server.id
        && observed.is_in_zone(&scope.zone)
        && observed.is_in_project(&scope.project_id)
        && tags_match_identity(&observed.tags, identity)
}

/// Reports whether `tags` carry exactly `identity`'s production tag pair.
fn tags_match_identity(tags: &[String], identity: &RunIdentity) -> bool {
    let Ok(Some(parsed)) = parse_production_tags(tags) else {
        return false;
    };
    parsed.run_tag == identity.run_tag()
        && parsed.expires_at_epoch_secs == identity.expires_at_epoch_secs()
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
