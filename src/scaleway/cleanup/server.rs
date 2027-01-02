//! Server teardown helpers for ownership-aware cleanup.
//!
//! Each helper acts on one server through the injected provider ports and
//! records every failure in the caller's accumulator so one failed step does
//! not hide another.

use std::collections::HashMap;

use super::{CleanupProvider, TeardownAttempt};
use crate::{
    backend::InstanceHandle,
    ownership::{ResourceLedger, ResourceRef},
    scaleway::{
        ScalewayBackendError,
        cleanup_support::{CleanupAccumulator, DetachOutcome, DetachSet},
        lifecycle::{
            models::{Presence, ServerModel, VolumeModel},
            records::{classify_unrecorded, record_unrecorded, volume_ref},
        },
    },
};

/// Cleans one owned server, if the provider still has it.
pub(super) async fn clean_owned_server<P: CleanupProvider>(
    provider: &P,
    server_ref: &ResourceRef,
    ledger: &ResourceLedger,
    acc: &mut CleanupAccumulator,
) {
    // A recovered server that could not be written to the journal, or one
    // whose create-time root is unproven, must keep its resources: deleting
    // them would destroy an allocation whose identifiers a later recovery
    // could no longer find. Powering the guest off is still safe because it
    // deletes no volume.
    if acc.is_blocked(server_ref) {
        power_off_blocked_server(provider, server_ref, ledger, acc).await;
        return;
    }
    // Every operation below is scoped to the ledger's zone, so a record
    // from another zone would be read and deleted through the wrong one.
    if server_ref.zone() != ledger.scope().zone {
        acc.add(
            server_ref.clone(),
            format!(
                "recorded in zone {zone}, but the ledger is scoped to {scope}",
                zone = server_ref.zone(),
                scope = ledger.scope().zone
            ),
        );
        return;
    }
    match provider.server_presence(server_ref, &acc.project_id).await {
        Ok(Presence::ConfirmedAbsent) => acc.removed(server_ref.clone()),
        Ok(Presence::Present(server)) => {
            let classified = classify_unrecorded(provider, &server, ledger).await;
            if let Err(error) = classified.and_then(|records| record_unrecorded(ledger, records)) {
                // Deleting the server before its unrecorded root and IPs
                // are durable would lose the only way to rediscover them.
                // The server is named as the residual because its own
                // delete is what must not proceed; an unresolved root
                // records no volume, so the screen text keeps it visible.
                let cause =
                    format!("unrecorded resources could not be recorded before deletion: {error}");
                acc.add(server_ref.clone(), cause);
                return;
            }
            clean_present_server(provider, &server, ledger, acc).await;
        }
        Err(error) => acc.add(server_ref.clone(), error.to_string()),
    }
}

/// Powers off a server whose teardown is blocked, without deleting it.
///
/// Deletion stays blocked while a resource is protected, but a running
/// instance would keep billing. Powering off deletes no attached volume, so
/// it is safe; a presence or power-off failure is reported beside the
/// blocked residual.
async fn power_off_blocked_server<P: CleanupProvider>(
    provider: &P,
    server_ref: &ResourceRef,
    ledger: &ResourceLedger,
    acc: &mut CleanupAccumulator,
) {
    if server_ref.zone() != ledger.scope().zone {
        return;
    }
    match provider.server_presence(server_ref, &acc.project_id).await {
        Ok(Presence::ConfirmedAbsent) => {}
        Ok(Presence::Present(server)) => {
            if let Err(error) = provider
                .power_off_if_needed(server_ref.zone(), &server.snapshot(), &acc.project_id)
                .await
            {
                acc.add(
                    server_ref.clone(),
                    format!("retained server could not be powered off: {error}"),
                );
            }
        }
        Err(error) => acc.add(
            server_ref.clone(),
            format!("retained server presence could not be checked: {error}"),
        ),
    }
}

/// Powers off, detaches preserved volumes, and deletes a present server.
///
/// A teardown read or detach that answers not found does not prove the
/// server is gone, so absence is confirmed through an identity-checked
/// presence read before anything else. When that read still finds the
/// server, one restart runs the teardown from the verified attachment map
/// the read reports; a second not-found answer is reported as residue
/// rather than retried forever.
pub(super) async fn clean_present_server<P: CleanupProvider>(
    provider: &P,
    server: &ServerModel,
    ledger: &ResourceLedger,
    acc: &mut CleanupAccumulator,
) {
    let zone = ledger.scope().zone;
    let mut current = server.clone();
    let mut has_restarted = false;
    loop {
        if teardown_present_server(provider, &current, ledger, acc).await
            == TeardownAttempt::Finished
        {
            return;
        }
        let server_ref = ResourceRef::server(&current.id, &zone);
        match provider.server_presence(&server_ref, &acc.project_id).await {
            Ok(Presence::ConfirmedAbsent) => {
                acc.removed(server_ref);
                return;
            }
            Ok(Presence::Present(refreshed)) if !has_restarted => {
                has_restarted = true;
                current = refreshed;
            }
            Ok(Presence::Present(_)) => {
                acc.add(
                    server_ref,
                    "server remained present after a not-found teardown read",
                );
                return;
            }
            Err(error) => {
                acc.add(server_ref, error.to_string());
                return;
            }
        }
    }
}

/// Runs one teardown pass for a server the provider reported present.
pub(super) async fn teardown_present_server<P: CleanupProvider>(
    provider: &P,
    server: &ServerModel,
    ledger: &ResourceLedger,
    acc: &mut CleanupAccumulator,
) -> TeardownAttempt {
    let zone = ledger.scope().zone;
    let server_ref = ResourceRef::server(&server.id, &zone);
    let handle = InstanceHandle {
        id: server.id.clone(),
        zone: zone.clone(),
        boot_volume: None,
        provisioned: None,
    };

    if !power_off_before_teardown(provider, server, &zone, acc).await {
        return TeardownAttempt::Finished;
    }

    // Re-read after power-off: a volume attached since the first read would
    // otherwise stay attached through the delete. An absent map is not proof.
    let (refreshed, attachments) = match refresh_before_teardown(provider, &server_ref, acc).await {
        RefreshOutcome::Refreshed(pair) => *pair,
        RefreshOutcome::Vanished => return TeardownAttempt::Vanished,
        RefreshOutcome::Failed => return TeardownAttempt::Finished,
    };
    // Record resources the first read omitted before building the detach
    // set; a failed classification leaves the server in place for later.
    let classified = classify_unrecorded(provider, &refreshed, ledger).await;
    if let Err(error) = classified.and_then(|records| record_unrecorded(ledger, records)) {
        let cause = format!("unrecorded resources could not be recorded before detach: {error}");
        acc.add(server_ref, cause);
        return TeardownAttempt::Finished;
    }
    let uncertainty = attachment_uncertainty(ledger, &attachments, &server_ref, acc);
    if uncertainty == AttachmentUncertainty::Unobserved {
        return TeardownAttempt::Finished;
    }
    let detach = DetachSet::for_volumes(&attachments, ledger, &zone);
    match detach_preserved(provider, &handle, &detach, acc).await {
        // The detachment was verified, so the delete may proceed once a
        // previously ambiguous cache attachment is recorded as resolved.
        DetachOutcome::Detached => {
            if uncertainty == AttachmentUncertainty::Observed
                && let Err(error) = ledger.clear_attachment_uncertain()
            {
                acc.add(
                    server_ref,
                    format!("cache attachment uncertainty could not be cleared: {error}"),
                );
                return TeardownAttempt::Finished;
            }
            delete_and_verify_server(provider, &server_ref, acc).await;
            TeardownAttempt::Finished
        }
        DetachOutcome::ServerGone => TeardownAttempt::Vanished,
        DetachOutcome::Failed => {
            acc.add(
                server_ref,
                "not deleted while a preserved volume may remain attached",
            );
            TeardownAttempt::Finished
        }
    }
}

/// Powers off a server before its teardown, reporting a failure as residual.
///
/// Returns `true` when the provider accepted the power-off, or when the server
/// was already stopped.
async fn power_off_before_teardown<P: CleanupProvider>(
    provider: &P,
    server: &ServerModel,
    zone: &str,
    acc: &mut CleanupAccumulator,
) -> bool {
    match provider
        .power_off_if_needed(zone, &server.snapshot(), &acc.project_id)
        .await
    {
        Ok(()) => true,
        Err(error) => {
            acc.add(
                ResourceRef::server(&server.id, zone),
                format!("power off failed: {error}"),
            );
            false
        }
    }
}

/// The result of re-reading a server after its power-off.
enum RefreshOutcome {
    /// The server and its current attachments.
    Refreshed(Box<(ServerModel, HashMap<String, VolumeModel>)>),
    /// The provider answered not found, so the server may already be gone.
    Vanished,
    /// The refresh failed; the failure has been recorded as residual.
    Failed,
}

/// Re-reads the server after power-off so the detach set sees current state.
async fn refresh_before_teardown<P: CleanupProvider>(
    provider: &P,
    server_ref: &ResourceRef,
    acc: &mut CleanupAccumulator,
) -> RefreshOutcome {
    match provider
        .get_server_for_teardown(server_ref, &acc.project_id)
        .await
    {
        Ok(pair) => RefreshOutcome::Refreshed(Box::new(pair)),
        Err(ScalewayBackendError::NotFound { .. }) => RefreshOutcome::Vanished,
        Err(error) => {
            acc.add(
                server_ref.clone(),
                format!("refresh before delete failed: {error}"),
            );
            RefreshOutcome::Failed
        }
    }
}

/// Whether a recorded cache attachment may still be in flight.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum AttachmentUncertainty {
    /// No ambiguous attachment is recorded.
    NotMarked,
    /// The marker names a cache now observed attached to the server.
    Observed,
    /// The marker names a cache absent from the server's attachments.
    Unobserved,
}

/// Checks a recorded attachment uncertainty against the server's attachments.
///
/// An unobserved cache blocks deletion: the timed-out PATCH may commit after
/// this read, so the server is left in place and named as residual. Returns
/// the state so the caller knows when a verified detach resolves it.
fn attachment_uncertainty(
    ledger: &ResourceLedger,
    attachments: &HashMap<String, VolumeModel>,
    server_ref: &ResourceRef,
    acc: &mut CleanupAccumulator,
) -> AttachmentUncertainty {
    let Some(uncertain_volume) = ledger.attachment_uncertain() else {
        return AttachmentUncertainty::NotMarked;
    };
    if attachments
        .values()
        .any(|volume| volume.id == uncertain_volume)
    {
        return AttachmentUncertainty::Observed;
    }
    acc.add(
        server_ref.clone(),
        format!(
            concat!(
                "cache volume {uncertain_volume} attachment outcome is uncertain and ",
                "it is not attached; refusing to delete the server while the ",
                "attachment may still commit"
            ),
            uncertain_volume = uncertain_volume,
        ),
    );
    AttachmentUncertainty::Unobserved
}

/// Detaches every unconfirmed volume and reports any failure.
pub(super) async fn detach_preserved<P: CleanupProvider>(
    provider: &P,
    handle: &InstanceHandle,
    detach: &DetachSet<'_>,
    acc: &mut CleanupAccumulator,
) -> DetachOutcome {
    match provider.detach_volumes(handle, detach.ledger).await {
        Ok(()) => DetachOutcome::Detached,
        // The server vanished between the refresh and the patch, so no
        // preserved volume remains attached to it; the caller verifies the
        // absence and records it as removed.
        Err(ScalewayBackendError::NotFound { .. }) => DetachOutcome::ServerGone,
        Err(error) => {
            let mut reported = false;
            for volume in detach.attached_volumes() {
                acc.add(
                    volume_ref(volume, detach.zone),
                    format!("detach failed: {error}"),
                );
                reported = true;
            }
            // A volume attached after the refresh is not in this set, so
            // the server is named instead: the error still names the
            // lingering volume, and the server must not be deleted.
            if !reported {
                acc.add(
                    ResourceRef::server(&handle.id, &handle.zone),
                    format!("detach failed: {error}"),
                );
            }
            DetachOutcome::Failed
        }
    }
}

/// Deletes the server and confirms its absence.
pub(super) async fn delete_and_verify_server<P: CleanupProvider>(
    provider: &P,
    server_ref: &ResourceRef,
    acc: &mut CleanupAccumulator,
) {
    match provider.delete_server(server_ref).await {
        Ok(()) | Err(ScalewayBackendError::NotFound { .. }) => {}
        Err(error) => {
            acc.add(server_ref.clone(), format!("delete failed: {error}"));
            return;
        }
    }

    match provider.server_presence(server_ref, &acc.project_id).await {
        Ok(Presence::ConfirmedAbsent) => acc.removed(server_ref.clone()),
        Ok(Presence::Present(_)) => {
            acc.add(server_ref.clone(), "server is still present after deletion");
        }
        Err(error) => acc.add(server_ref.clone(), error.to_string()),
    }
}
