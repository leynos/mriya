//! Resolution and verification of the create-reported root volume.
//!
//! A create response records the identifier of the root volume it reported as
//! create-time evidence. Cleanup may run with that identifier recorded but no
//! per-family volume entry: the family lookup failed during create, or the
//! entry was lost. When the server is gone or no longer reports that volume,
//! nothing else in cleanup verifies it. This step resolves its storage family
//! and records it as owned so the volume pass deletes or verifies it; when the
//! family cannot be resolved the allocation stays unresolved.

use super::CleanupProvider;
use crate::{
    ownership::{Disposition, ResourceKind, ResourceLedger, ResourceRef, StorageFamily},
    scaleway::{
        cleanup_support::CleanupAccumulator,
        lifecycle::records::{recorded_volume, resolve_storage_family},
    },
};

/// Resolves a recorded create-time root not already represented in the ledger.
///
/// A ledger entry already exists for the root when classification observed the
/// matching attachment or when create recorded its family; in that case the
/// normal server and volume passes already own its fate. Otherwise the Block
/// Storage API decides which family owns the identifier and the root is
/// recorded as owned for the volume pass. A failed lookup keeps the allocation
/// unresolved and reports the cause rather than guessing an API.
pub(super) async fn verify_reported_root<P: CleanupProvider>(
    provider: &P,
    ledger: &ResourceLedger,
    acc: &mut CleanupAccumulator,
) {
    let Some(root_id) = ledger.reported_root_id() else {
        return;
    };
    if recorded_volume(ledger, &root_id).is_some() {
        return;
    }
    let zone = ledger.scope().zone;
    let family = match resolve_storage_family(provider, &zone, &root_id).await {
        Ok(family) => family,
        Err(error) => {
            ledger.mark_outcome_unknown_tolerant();
            acc.add_cause(format!(
                "reported root volume {root_id} storage family could not be resolved: {error}"
            ));
            return;
        }
    };
    let kind = match family {
        StorageFamily::Block => ResourceKind::BlockVolume,
        StorageFamily::Instance => ResourceKind::InstanceVolume,
    };
    let resource = ResourceRef::new(kind, root_id.as_str(), &zone).with_storage_family(family);
    if let Err(error) = ledger.record_durable(resource, Disposition::Owned) {
        ledger.mark_outcome_unknown_tolerant();
        acc.add_cause(format!(
            "reported root volume {root_id} could not be recorded: {error}"
        ));
    }
}
