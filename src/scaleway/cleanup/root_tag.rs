//! Root-volume tagging and identification for cleanup.

use super::CleanupProvider;
use crate::{
    ownership::{Disposition, ResourceKind, ResourceLedger, ResourceRef},
    scaleway::{ScalewayBackendError, cleanup_support::CleanupAccumulator},
};

/// Tags every owned root volume with the production identity before server
/// deletion, reporting any tagging failure as a root residual.
///
/// Returns whether owned servers may be deleted: a root that could not be
/// tagged keeps its server in place, so the sweep can still find a volume
/// with a production tag.
pub(super) async fn tag_owned_roots<P: CleanupProvider>(
    provider: &P,
    ledger: &ResourceLedger,
    acc: &mut CleanupAccumulator,
) -> bool {
    // A backend without a production identity (for example a benchmark or
    // test run) has no expiry tag to apply, so cleanup leaves tagging alone.
    if provider.production_identity().is_none() {
        return true;
    }
    let Some(resource) = sole_owned_root_resource(ledger) else {
        return true;
    };
    if acc.deadline_expired() {
        acc.add(
            resource,
            "teardown budget expired before the root could be tagged with the production identity",
        );
        return false;
    }
    match provider.tag_owned_volume(&resource).await {
        Ok(()) | Err(ScalewayBackendError::NotFound { .. }) => true,
        Err(error) => {
            acc.add(
                resource,
                format!("owned root volume could not be tagged: {error}"),
            );
            false
        }
    }
}

/// Returns the owned root volume reference recorded for this allocation.
///
/// The root is identified by the create-reported root when one exists; an
/// older or recovered journal that predates that evidence falls back to the
/// sole volume the server reports attached at index `"0"`.
pub(super) fn sole_owned_root_resource(ledger: &ResourceLedger) -> Option<ResourceRef> {
    if let Some(resource) = owned_root_from_reported_root(ledger) {
        return Some(resource);
    }
    // Without create-time evidence the only safe candidate is a ledger with
    // exactly one owned volume; with several, the root cannot be identified
    // without risking a misleading expiry tag on a cache or attached volume.
    let mut owned_volumes = ledger
        .entries_with(Disposition::Owned)
        .into_iter()
        .filter(|entry| {
            matches!(
                entry.resource.kind(),
                ResourceKind::InstanceVolume | ResourceKind::BlockVolume
            )
        });
    let first = owned_volumes.next()?.resource;
    if owned_volumes.next().is_some() {
        return None;
    }
    Some(first)
}

/// Finds the owned root volume from the ledger's create-reported root.
fn owned_root_from_reported_root(ledger: &ResourceLedger) -> Option<ResourceRef> {
    let root_id = ledger.durable_reported_root_id()?;
    ledger.durable_volume(&root_id).map(|entry| entry.resource)
}
