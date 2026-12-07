//! Reconciliation of interrupted creates during ownership-aware cleanup.
//!
//! These helpers discover a server or volume whose create response was lost,
//! record it durably, and keep an unresolved outcome from being settled.

use crate::{
    ownership::{PendingCreate, ResourceKind, ResourceLedger, ResourceRef},
    scaleway::{
        ScalewayBackend,
        ScalewayBackendError,
        cleanup_support::CleanupAccumulator,
        lifecycle::{
            models::{ServerModel, VolumeModel},
            records::record_server_creation,
        },
    },
};

/// Clears an in-flight marker, keeping the journal unresolved if the clear
/// cannot be written.
fn settle_pending_create(ledger: &ResourceLedger, pending: bool) {
    if pending && ledger.clear_pending_create().is_err() {
        ledger.mark_outcome_unknown();
    }
}

/// Records a server and its root/IPs discovered by reconciliation.
fn record_reconciled_server(server: &ServerModel, ledger: &ResourceLedger, pending: bool) {
    record_server_creation(server, ledger);
    settle_pending_create(ledger, pending);
}

/// Returns the server's pending state when it still needs reconciliation.
fn server_reconciliation_state(ledger: &ResourceLedger) -> Option<bool> {
    let pending = matches!(ledger.pending_create(), Some(PendingCreate::Server));
    if !ledger.entries_of(ResourceKind::Server).is_empty() {
        settle_pending_create(ledger, pending);
        return None;
    }
    (pending || ledger.has_unknown_outcome()).then_some(pending)
}

/// Reports whether a volume still needs reconciliation.
fn volume_reconciliation_needed(ledger: &ResourceLedger) -> bool {
    let pending = matches!(ledger.pending_create(), Some(PendingCreate::Volume));
    if pending && !ledger.entries_of(ResourceKind::InstanceVolume).is_empty() {
        settle_pending_create(ledger, true);
        return false;
    }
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
fn record_reconciled_volume(
    volume: &VolumeModel,
    ledger: &ResourceLedger,
    acc: &mut CleanupAccumulator,
    pending: bool,
) {
    let zone = if volume.zone.trim().is_empty() {
        ledger.scope().zone
    } else {
        volume.zone.clone()
    };
    if let Err(error) = ledger.record_durable(
        ResourceRef::instance_volume(&volume.id, &zone),
        crate::ownership::Disposition::Owned,
    ) {
        ledger.mark_outcome_unknown();
        acc.add_cause(format!(
            "the recovered volume {volume_id} was not recorded: {error}",
            volume_id = volume.id
        ));
        return;
    }
    settle_pending_create(ledger, pending);
}

impl ScalewayBackend {
    /// Records a server found by tag when the ledger has no server identifier.
    ///
    /// This is the recovery path for an interrupted allocation: the tag was
    /// persisted before the create request, and the server it found is ours.
    pub(super) async fn reconcile_missing_server(
        &self,
        ledger: &ResourceLedger,
        acc: &mut CleanupAccumulator,
    ) {
        let Some(pending) = server_reconciliation_state(ledger) else {
            return;
        };
        match self.find_or_reconcile_server(ledger, pending).await {
            Ok(Some(server)) => record_reconciled_server(&server, ledger, pending),
            Ok(None) if pending => acc.add_cause(format!(
                "server create outcome unresolved: no server matched tag {tag}",
                tag = ledger.tag()
            )),
            Ok(None) => {}
            Err(error) => acc.add_cause(format!("server reconciliation failed: {error}")),
        }
    }

    /// Finds or polls for the server named by an unresolved create.
    async fn find_or_reconcile_server(
        &self,
        ledger: &ResourceLedger,
        pending: bool,
    ) -> Result<Option<ServerModel>, ScalewayBackendError> {
        let scope = ledger.scope();
        if pending || ledger.has_unknown_outcome() {
            // An unresolved create may still be settling, so use the bounded
            // polling reconciliation rather than one listing.
            self.reconcile_server(&ledger.tag(), &scope).await
        } else {
            self.find_server_by_tag(&ledger.tag(), &scope).await
        }
    }

    /// Records a volume found by tag when an interrupted create recorded none.
    ///
    /// Without this lookup the outcome could be resolved and the journal
    /// removed while a volume the provider accepted stayed allocated. A lookup
    /// failure leaves the unknown-outcome flag set, so the journal survives
    /// until a later recovery can reconcile it.
    pub(super) async fn reconcile_missing_volume(
        &self,
        ledger: &ResourceLedger,
        acc: &mut CleanupAccumulator,
    ) {
        if !volume_reconciliation_needed(ledger) {
            return;
        }
        let pending = matches!(ledger.pending_create(), Some(PendingCreate::Volume));
        let scope = ledger.scope();
        match self.reconcile_volume(&ledger.tag(), &scope).await {
            Ok(Some(volume)) => record_reconciled_volume(&volume, ledger, acc, pending),
            Ok(None) => acc.add_cause(format!(
                "allocation outcome unknown: no server or volume matched tag {tag}",
                tag = ledger.tag()
            )),
            Err(error) => acc.add_cause(format!("volume reconciliation failed: {error}")),
        }
    }
}
