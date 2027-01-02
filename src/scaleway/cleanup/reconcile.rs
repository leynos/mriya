//! Reconciliation of interrupted creates during ownership-aware cleanup.
//!
//! These helpers discover a server or volume whose create response was lost,
//! record it durably, and keep an unresolved outcome from being settled.

use super::CleanupProvider;
use crate::{
    ownership::{Disposition, PendingCreate, ResourceKind, ResourceLedger, ResourceRef},
    scaleway::{
        ScalewayBackendError,
        cleanup_support::CleanupAccumulator,
        lifecycle::{
            models::{ServerModel, VolumeModel},
            records::{ClassifyError, record_server_creation, recorded_volume},
        },
        ports::ProviderReads,
    },
};

/// Clears an in-flight marker, keeping the journal unresolved if the clear
/// cannot be written.
///
/// The unknown-outcome mark is tolerant: the clear that just failed means the
/// journal is already unwritable, and the recorded marker still tells recovery
/// to reconcile the tag.
fn settle_pending_create(ledger: &ResourceLedger, pending: bool) {
    if pending && ledger.clear_pending_create().is_err() {
        ledger.mark_outcome_unknown_tolerant();
    }
}

/// Records a server and its root/IPs discovered by reconciliation.
///
/// The pending marker is settled only once every recovered resource is
/// durable; an error leaves the marker in place so a later recovery retries.
fn record_reconciled_server(
    server: &ServerModel,
    ledger: &ResourceLedger,
    pending: bool,
) -> Result<(), ClassifyError> {
    record_server_creation(server, ledger)?;
    settle_pending_create(ledger, pending);
    Ok(())
}

/// Returns the server's pending state when it still needs reconciliation.
///
/// A server already in memory is not proof its recovered batch is durable.
/// When the outcome is still unknown, reconciliation runs again so an
/// unwritable journal keeps blocking teardown on every retry rather than
/// treating the memory-only record as settled.
fn server_reconciliation_state(ledger: &ResourceLedger) -> Option<bool> {
    let pending = matches!(ledger.pending_create(), Some(PendingCreate::Server));
    if !pending && !ledger.has_unknown_outcome() {
        return None;
    }
    if !ledger.entries_of(ResourceKind::Server).is_empty() && !ledger.has_unknown_outcome() {
        settle_pending_create(ledger, pending);
        return None;
    }
    Some(pending)
}

/// Reports whether a volume still needs reconciliation.
///
/// A pending-volume marker is reconciled by tag even when an earlier volume is
/// already recorded: `init` records its cache before any later allocation, so
/// an existing `InstanceVolume` entry does not prove the pending allocation was
/// recorded. Reconciliation settles the marker only after a recovered volume is
/// durable.
fn volume_reconciliation_needed(ledger: &ResourceLedger) -> bool {
    let pending = matches!(ledger.pending_create(), Some(PendingCreate::Volume));
    if !pending && !ledger.has_unknown_outcome() {
        return false;
    }
    pending || !has_recorded_allocation(ledger)
}

/// Reports whether any server or volume is already recorded.
fn has_recorded_allocation(ledger: &ResourceLedger) -> bool {
    !ledger.entries_of(ResourceKind::Server).is_empty()
        || !ledger.entries_of(ResourceKind::InstanceVolume).is_empty()
}

/// Records a reconciled volume durably before cleanup deletes it.
///
/// A volume already present in the ledger keeps its recorded resource and
/// disposition: tag reconciliation only fills in a missing identifier, it must
/// not turn a retained cache into an owned one.
fn record_reconciled_volume(
    volume: &VolumeModel,
    ledger: &ResourceLedger,
    acc: &mut CleanupAccumulator,
    pending: bool,
) {
    let (resource, disposition) = recorded_volume(ledger, &volume.id).map_or_else(
        || {
            let zone = if volume.zone.trim().is_empty() {
                ledger.scope().zone
            } else {
                volume.zone.clone()
            };
            (
                ResourceRef::instance_volume(&volume.id, &zone),
                Disposition::Owned,
            )
        },
        |entry| (entry.resource, entry.disposition),
    );
    if let Err(error) = ledger.record_durable(resource, disposition) {
        // The volume exists but is only in memory. Keep the journal unresolved
        // so a later recovery can still reconcile the tag; the failed mark is
        // itself a warning because the record failure is already reported.
        ledger.mark_outcome_unknown_tolerant();
        acc.add_cause(format!(
            "the recovered volume {volume_id} was not recorded: {error}",
            volume_id = volume.id
        ));
        return;
    }
    settle_pending_create(ledger, pending);
}

/// Records a server found by tag when the ledger has no server identifier.
///
/// This is the recovery path for an interrupted allocation: the tag was
/// persisted before the create request, and the server it found is ours.
pub(super) async fn reconcile_missing_server<P: CleanupProvider>(
    reads: &P,
    ledger: &ResourceLedger,
    acc: &mut CleanupAccumulator,
) {
    let Some(pending) = server_reconciliation_state(ledger) else {
        return;
    };
    if acc.deadline_expired() {
        acc.add_cause("teardown budget expired before server reconciliation");
        return;
    }
    match find_or_reconcile_server(reads, ledger, pending).await {
        Ok(Some(server)) => {
            reads.record_known_resource("instance", &server.id);
            if let Err(error) = record_reconciled_server(&server, ledger, pending) {
                // The recovered server and its attachments are in memory
                // only. Keep the journal unresolved, report the server as
                // residual, and block its teardown: deleting it would
                // destroy an allocation whose identifiers the journal
                // cannot name.
                ledger.mark_outcome_unknown_tolerant();
                let server_ref = ResourceRef::server(&server.id, &ledger.scope().zone);
                acc.block(
                    server_ref,
                    format!(
                        "the recovered server {server_id} was not recorded: {error}",
                        server_id = server.id
                    ),
                );
            }
        }
        Ok(None) if pending => acc.add_cause(format!(
            "server create outcome unresolved: no server matched tag {tag}",
            tag = ledger.tag()
        )),
        Ok(None) => {}
        Err(error) => acc.add_cause(format!("server reconciliation failed: {error}")),
    }
}

/// Finds or polls for the server named by an unresolved create.
async fn find_or_reconcile_server<R: ProviderReads>(
    reads: &R,
    ledger: &ResourceLedger,
    pending: bool,
) -> Result<Option<ServerModel>, ScalewayBackendError> {
    let scope = ledger.scope();
    if pending || ledger.has_unknown_outcome() {
        // An unresolved create may still be settling, so use the bounded
        // polling reconciliation rather than one listing.
        reads.reconcile_server(&ledger.tag(), &scope).await
    } else {
        reads.find_server_by_tag(&ledger.tag(), &scope).await
    }
}

/// Records a volume found by tag when an interrupted create recorded none.
///
/// Without this lookup the outcome could be resolved and the journal
/// removed while a volume the provider accepted stayed allocated. A lookup
/// failure leaves the unknown-outcome flag set, so the journal survives
/// until a later recovery can reconcile it.
pub(super) async fn reconcile_missing_volume<P: CleanupProvider>(
    reads: &P,
    ledger: &ResourceLedger,
    acc: &mut CleanupAccumulator,
) {
    if !volume_reconciliation_needed(ledger) {
        return;
    }
    if acc.deadline_expired() {
        acc.add_cause("teardown budget expired before volume reconciliation");
        return;
    }
    let pending = matches!(ledger.pending_create(), Some(PendingCreate::Volume));
    let scope = ledger.scope();
    match reads.reconcile_volume(&ledger.tag(), &scope).await {
        Ok(Some(volume)) => {
            reads.record_known_resource("volume", &volume.id);
            record_reconciled_volume(&volume, ledger, acc, pending);
        }
        Ok(None) => acc.add_cause(format!(
            "allocation outcome unknown: no server or volume matched tag {tag}",
            tag = ledger.tag()
        )),
        Err(error) => acc.add_cause(format!("volume reconciliation failed: {error}")),
    }
}
