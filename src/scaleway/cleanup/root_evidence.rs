//! Resolution and verification of the create-reported root volume.
//!
//! A create response records the identifier of the root volume it reported as
//! create-time evidence. Cleanup may run with that identifier recorded but no
//! verified per-family volume entry: the family lookup failed during create,
//! or the entry was lost. This step runs before any owned server is deleted,
//! asks both APIs through identity- and scope-checked presence reads, and
//! either records the proven family as owned or confirms the root absent. A
//! failed or contradictory lookup keeps the allocation unresolved and blocks
//! server deletion so cleanup cannot settle an unverified root.

use super::CleanupProvider;
use crate::{
    ownership::{Disposition, ResourceKind, ResourceLedger, ResourceRef, StorageFamily},
    scaleway::{
        cleanup_support::CleanupAccumulator,
        lifecycle::{records::recorded_volume, resolve_family_or_absence},
    },
};

/// Resolves a recorded create-time root before any server is deleted.
///
/// Returns `true` when the root is already recorded, proven present and
/// recorded durably as owned, confirmed absent by both APIs, or not recorded
/// at all. Returns `false` when either presence read failed, the overlapping
/// representations contradict each other, or the durable record failed; in
/// that case the allocation is marked unknown and the caller must leave owned
/// servers undeleted.
pub(super) async fn verify_reported_root<P: CleanupProvider>(
    provider: &P,
    ledger: &ResourceLedger,
    acc: &mut CleanupAccumulator,
) -> bool {
    let Some(root_id) = ledger.reported_root_id() else {
        return true;
    };
    if recorded_volume(ledger, &root_id).is_some() {
        return true;
    }
    let scope = ledger.scope();
    let family =
        match resolve_family_or_absence(provider, &root_id, &scope.zone, &scope.project_id).await {
            Ok(Some(family)) => family,
            Ok(None) => return true,
            Err(error) => {
                ledger.mark_outcome_unknown_tolerant();
                acc.add_cause(format!(
                    "reported root volume {root_id} storage family could not be resolved: {error}"
                ));
                return false;
            }
        };
    let kind = match family {
        StorageFamily::Block => ResourceKind::BlockVolume,
        StorageFamily::Instance => ResourceKind::InstanceVolume,
    };
    let resource =
        ResourceRef::new(kind, root_id.as_str(), scope.zone.as_str()).with_storage_family(family);
    if let Err(error) = ledger.record_durable(resource, Disposition::Owned) {
        ledger.mark_outcome_unknown_tolerant();
        acc.add_cause(format!(
            "reported root volume {root_id} could not be recorded: {error}"
        ));
        return false;
    }
    true
}
