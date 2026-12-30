//! One teardown pass for a server the provider reports present.
//!
//! The pass powers the guest off, re-reads its current attachments, detaches
//! preserved volumes, and deletes the server only once detachment is verified.
//! Every failure is recorded in the caller's accumulator so one step does not
//! hide another.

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

/// Runs one teardown pass for a server the provider reported present.
pub(super) async fn teardown_present_server<P: CleanupProvider>(
    provider: &P,
    server: &ServerModel,
    ledger: &ResourceLedger,
    acc: &mut CleanupAccumulator,
) -> TeardownAttempt {
    let zone = ledger.scope().zone;
    let server_ref = ResourceRef::server(&server.id, &zone);
    if acc.deadline_expired() {
        acc.budget_expired(server_ref);
        return TeardownAttempt::Finished;
    }
    if !power_off_before_teardown(provider, server, &zone, acc).await {
        return TeardownAttempt::Finished;
    }
    if acc.deadline_expired() {
        acc.budget_expired(server_ref.clone());
        return TeardownAttempt::Finished;
    }
    let (attachments, uncertainty) =
        match prepare_attachments(provider, &server_ref, ledger, acc).await {
            PreparedAttachments::Ready(pair, uncertainty) => (pair, uncertainty),
            PreparedAttachments::Stop(outcome) => return outcome,
        };
    if acc.deadline_expired() {
        acc.budget_expired(server_ref);
        return TeardownAttempt::Finished;
    }
    let handle = InstanceHandle {
        id: server.id.clone(),
        zone,
        boot_volume: None,
    };
    let detach = DetachSet::for_volumes(&attachments, ledger, &handle.zone);
    match detach_preserved(provider, &handle, &detach, acc).await {
        // The detachment was verified, so the delete may proceed once a
        // previously ambiguous cache attachment is recorded as resolved.
        DetachOutcome::Detached => {
            complete_detached(
                DetachedServer {
                    provider,
                    server_ref: &server_ref,
                    ledger,
                    uncertainty,
                },
                acc,
            )
            .await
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

/// Attachments and uncertainty prepared after the server was powered off.
enum PreparedAttachments {
    /// Fresh attachments and the recorded uncertainty state.
    Ready(HashMap<String, VolumeModel>, AttachmentUncertainty),
    /// Teardown must stop with this outcome.
    Stop(TeardownAttempt),
}

/// Refreshes the server after power-off and classifies its unrecorded resources.
async fn prepare_attachments<P: CleanupProvider>(
    provider: &P,
    server_ref: &ResourceRef,
    ledger: &ResourceLedger,
    acc: &mut CleanupAccumulator,
) -> PreparedAttachments {
    // Re-read after power-off: a volume attached since the first read would
    // otherwise stay attached through the delete. An absent map is not proof.
    let (refreshed, attachments) = match refresh_before_teardown(provider, server_ref, acc).await {
        RefreshOutcome::Refreshed(pair) => *pair,
        RefreshOutcome::Vanished => return PreparedAttachments::Stop(TeardownAttempt::Vanished),
        RefreshOutcome::Failed => {
            return PreparedAttachments::Stop(TeardownAttempt::Finished);
        }
    };
    // Record resources the first read omitted before building the detach
    // set; a failed classification leaves the server in place for later.
    let classified = classify_unrecorded(provider, &refreshed, ledger).await;
    if let Err(error) = classified.and_then(|records| record_unrecorded(ledger, records)) {
        let cause = format!("unrecorded resources could not be recorded before detach: {error}");
        acc.add(server_ref.clone(), cause);
        return PreparedAttachments::Stop(TeardownAttempt::Finished);
    }
    let uncertainty = attachment_uncertainty(ledger, &attachments, server_ref, acc);
    if uncertainty == AttachmentUncertainty::Unobserved {
        return PreparedAttachments::Stop(TeardownAttempt::Finished);
    }
    PreparedAttachments::Ready(attachments, uncertainty)
}

/// The server and state needed to delete it after detached verification.
struct DetachedServer<'a, P: CleanupProvider> {
    /// Provider used for the delete.
    provider: &'a P,
    /// Reference to the server being deleted.
    server_ref: &'a ResourceRef,
    /// Ledger holding the attachment uncertainty marker.
    ledger: &'a ResourceLedger,
    /// Recorded uncertainty state after detach.
    uncertainty: AttachmentUncertainty,
}

/// Deletes the server after its preserved volumes were verified detached.
async fn complete_detached<P: CleanupProvider>(
    context: DetachedServer<'_, P>,
    acc: &mut CleanupAccumulator,
) -> TeardownAttempt {
    let DetachedServer {
        provider,
        server_ref,
        ledger,
        uncertainty,
    } = context;
    if uncertainty == AttachmentUncertainty::Observed
        && let Err(error) = ledger.clear_attachment_uncertain()
    {
        acc.add(
            server_ref.clone(),
            format!("cache attachment uncertainty could not be cleared: {error}"),
        );
        return TeardownAttempt::Finished;
    }
    if acc.deadline_expired() {
        acc.budget_expired(server_ref.clone());
        return TeardownAttempt::Finished;
    }
    delete_and_verify_server(provider, server_ref, acc).await;
    TeardownAttempt::Finished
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
async fn detach_preserved<P: CleanupProvider>(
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
async fn delete_and_verify_server<P: CleanupProvider>(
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
    if acc.deadline_expired() {
        acc.budget_expired(server_ref.clone());
        return;
    }

    match provider.server_presence(server_ref, &acc.project_id).await {
        Ok(Presence::ConfirmedAbsent) => acc.removed(server_ref.clone()),
        Ok(Presence::Present(_)) => {
            acc.add(server_ref.clone(), "server is still present after deletion");
        }
        Err(error) => acc.add(server_ref.clone(), error.to_string()),
    }
}
