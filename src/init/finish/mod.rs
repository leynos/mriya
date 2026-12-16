//! Cleanup and outcome composition for the init orchestrator.
//!
//! Initialization has one cleanup path and three outcomes: the volume was
//! deleted before formatting, the volume was retained and its identifier is in
//! configuration, or the volume was retained and must be recovered by
//! identifier. Each outcome keeps the primary failure and reports what happened
//! to the volume.

use std::fmt::{Display, Write as _};

use super::{
    CleanupOutcome,
    InitError,
    InitOrchestrator,
    InitOutcome,
    InitRecovery,
    InitRequest,
    failure::{after_unknown_volume, after_volume},
    outcome::{
        clear_journal,
        interrupted_note,
        journal_residue_note,
        recovery_hint,
        render_init_recovery,
        retained_note,
        retained_volume_note,
    },
    retain::CleanupStop,
};
use crate::{
    backend::Backend,
    cancel::{Cancellation, Signal},
    cleanup::CleanupFailure,
    config_store::ConfigWriter,
    ownership::{ResourceKind, ResourceLedger},
    sync::CommandRunner,
    volume::{VolumeBackend, VolumeHandle},
};

/// Inputs shared by the init steps and their cleanup.
#[derive(Clone, Copy)]
pub(super) struct InitContext<'a> {
    /// The request that describes the volume to prepare.
    pub(super) request: &'a InitRequest,
    /// The run's ownership ledger.
    pub(super) ledger: &'a ResourceLedger,
    /// Cancellation view shared with the signal listener.
    pub(super) cancellation: &'a Cancellation,
}

impl<B, R, W> InitOrchestrator<B, R, W>
where
    B: Backend + VolumeBackend,
    B::Error: Display + Send + Sync + std::error::Error + 'static,
    R: CommandRunner,
    W: ConfigWriter,
{
    /// Promotes the volume to retained, cleans up, and records the ID.
    pub(super) async fn finish_success(
        &self,
        context: &InitContext<'_>,
        volume: &VolumeHandle,
    ) -> Result<InitOutcome, InitError<B::Error>> {
        let InitContext { ledger, .. } = *context;
        if let Err(error) = Self::promote_retained(ledger, volume) {
            return Err(self
                .finish_unrecorded_retention(context, volume, error)
                .await);
        }
        // The retained disposition is the durable safety marker now; a
        // leftover format flag is harmless because recovery only uses it to
        // preserve an owned volume.
        let _cleared = ledger.clear_format_pending();
        let warnings = match self.cleanup_retained(context).await {
            Ok(warnings) => warnings,
            Err(CleanupStop::Failed(failure)) => {
                let note = format!(
                    "{retained}; cleanup could not verify it: {failure}",
                    retained = retained_note(&volume.id)
                );
                return Err(after_volume(
                    InitError::Cleanup(failure.clone()),
                    volume,
                    note,
                    Some(failure),
                ));
            }
            Err(CleanupStop::Interrupted) => {
                return Err(after_volume(
                    InitError::Cleanup(CleanupFailure::new()),
                    volume,
                    interrupted_note(ledger, Some(&volume.id)),
                    None,
                ));
            }
        };
        self.write_retained(context, volume, warnings)
    }

    /// Cleans up after a failure before any volume identifier was recorded.
    pub(super) async fn finish_failure_without_volume(
        &self,
        context: &InitContext<'_>,
        primary: B::Error,
    ) -> InitError<B::Error> {
        let InitContext {
            request,
            ledger,
            cancellation,
        } = *context;
        let outcome = self.cleanup(ledger, cancellation).await;
        finish_failure_without_volume_after(request, ledger, primary, outcome)
    }

    /// Cleans up after a signal interrupted initialization.
    ///
    /// Used by the steps that run before the helper scope exists; the scope's
    /// teardown records the cleanup outcome and the caller uses
    /// [`finish_cancelled_after`] instead.
    pub(super) async fn finish_cancelled(&self, context: &InitContext<'_>) -> InitError<B::Error> {
        let InitContext {
            ledger,
            cancellation,
            ..
        } = *context;
        let outcome = self.cleanup(ledger, cancellation).await;
        finish_cancelled_after(context, outcome)
    }

    /// Runs backend cleanup, aborting it when a second signal arrives.
    pub(super) async fn cleanup(
        &self,
        ledger: &ResourceLedger,
        cancellation: &Cancellation,
    ) -> CleanupOutcome {
        tokio::select! {
            result = self.backend.cleanup(ledger) => match result {
                Ok(report) => CleanupOutcome::Completed(report),
                Err(error) => CleanupOutcome::Failed(error),
            },
            () = cancellation.repeated() => CleanupOutcome::Interrupted,
        }
    }
}

/// Composes a failure before any volume identifier was recorded with the
/// cleanup outcome the caller already has.
///
/// A completed cleanup keeps its own warnings, as `finish_cancelled_after`
/// does, so the primary failure never loses the cleanup diagnostics.
pub(super) fn finish_failure_without_volume_after<BackendError>(
    request: &InitRequest,
    ledger: &ResourceLedger,
    primary: BackendError,
    outcome: CleanupOutcome,
) -> InitError<BackendError>
where
    BackendError: std::error::Error + Send + Sync + 'static,
{
    let configured = request.configured_volume_id();
    match outcome {
        CleanupOutcome::Completed(report) => {
            // Nothing was recorded as owned, so the journal is settled
            // unless the unknown-outcome flag, a retained volume, or a
            // removal failure keeps it. That residue must reach the
            // operator: recovery needs the tag to reconcile the provider.
            let residue = journal_residue_note(ledger, configured);
            if residue.is_empty() && report.warnings.is_empty() {
                return InitError::Volume(primary);
            }
            after_unknown_volume(
                primary,
                ledger,
                format!(
                    "the allocation was cleaned up{residue}{warnings}",
                    warnings = warnings_note(&report.warnings)
                ),
                None,
            )
        }
        CleanupOutcome::Failed(failure) => after_unknown_volume(
            primary,
            ledger,
            format!("cleanup failed and the allocation may remain: {failure}"),
            Some(failure),
        ),
        CleanupOutcome::Interrupted => {
            after_unknown_volume(primary, ledger, interrupted_note(ledger, None), None)
        }
    }
}

/// Composes a failure that happened after the volume was created with the
/// cleanup outcome the provisioned teardown recorded.
pub(super) fn finish_failure_after_volume<BackendError>(
    context: &InitContext<'_>,
    volume: &VolumeHandle,
    primary: InitError<BackendError>,
    outcome: CleanupOutcome,
) -> InitError<BackendError>
where
    BackendError: std::error::Error + Send + Sync + 'static,
{
    let InitContext {
        request, ledger, ..
    } = *context;
    match outcome {
        CleanupOutcome::Completed(report) => {
            // The formatter instance is gone, but a volume retained after the
            // format marker was set needs its journal until configuration
            // names it; anything else cleanup verified deleted leaves no
            // residue.
            let residue = journal_residue_note(ledger, request.configured_volume_id());
            // A work failure after the format marker was set promotes the
            // volume to retained before cleanup runs, so cleanup verifies it
            // as preserved rather than deleting it. The note must say which
            // happened.
            let note = if retained_volume_id(ledger, volume).is_some() {
                retained_note(&volume.id)
            } else {
                format!(
                    "the new volume {volume_id} in zone {zone} was deleted",
                    volume_id = volume.id,
                    zone = volume.zone
                )
            };
            // Keep the completed cleanup's warnings on this path too, so a
            // work failure that is not the cleanup's own cause still carries
            // every cleanup diagnostic.
            after_volume(
                primary,
                volume,
                format!(
                    "{note}{residue}{warnings}",
                    warnings = warnings_note(&report.warnings)
                ),
                None,
            )
        }
        CleanupOutcome::Failed(failure) => {
            let note = format!(
                "cleanup failed, so the new volume {volume_id} in zone {zone} may remain: \
                 {failure}",
                volume_id = volume.id,
                zone = volume.zone
            );
            after_volume(primary, volume, note, Some(failure))
        }
        CleanupOutcome::Interrupted => after_volume(
            primary,
            volume,
            interrupted_note(ledger, retained_volume_id(ledger, volume)),
            None,
        ),
    }
}

/// Returns the volume's identifier when the ledger records it as retained.
fn retained_volume_id<'a>(ledger: &ResourceLedger, volume: &'a VolumeHandle) -> Option<&'a str> {
    ledger
        .find(ResourceKind::InstanceVolume, &volume.id)
        .is_some_and(|entry| !entry.is_deletable())
        .then_some(volume.id.as_str())
}

/// Composes a cancellation with the cleanup outcome the scope recorded.
pub(super) fn finish_cancelled_after<BackendError>(
    context: &InitContext<'_>,
    outcome: CleanupOutcome,
) -> InitError<BackendError>
where
    BackendError: std::error::Error + 'static,
{
    let InitContext {
        request,
        ledger,
        cancellation,
    } = *context;
    let signal = cancellation.signal().unwrap_or(Signal::Interrupt);
    let mut recovery = recovery_hint(ledger);
    let mut cleanup_failure = None;
    let mut warnings = Vec::new();
    let state = match outcome {
        CleanupOutcome::Completed(report) => {
            warnings.extend(report.warnings);
            // Owned resources are gone, so a journal with nothing left to
            // recover must not keep warning the operator. A retained volume
            // configuration does not name still needs its journal.
            recovery = clear_journal(ledger, request.configured_volume_id(), &mut warnings);
            if recovery.is_some() {
                String::from(
                    "cleanup verified the provisioned resources, but the recovery journal was kept",
                )
            } else {
                String::from("provisioned resources were cleaned up")
            }
        }
        CleanupOutcome::Failed(failure) => {
            let message = format!("ownership-aware cleanup did not complete: {failure}");
            cleanup_failure = Some(Box::new(failure));
            message
        }
        CleanupOutcome::Interrupted => {
            recovery = recovery_hint(ledger);
            let state = InitRecovery::CleanupInterruptedAfterSweep {
                journal: ledger.journal_path(),
            };
            render_init_recovery(&state)
        }
    };
    InitError::Cancelled {
        message: format!(
            "{signal_name} received; {state}{retained}{warnings}",
            signal_name = signal.as_str(),
            retained = retained_volume_note(ledger),
            warnings = warnings_note(&warnings)
        ),
        signal,
        cleanup: cleanup_failure,
        recovery,
    }
}

/// Renders collected cleanup warnings as diagnostic suffixes.
fn warnings_note(warnings: &[String]) -> String {
    warnings.iter().fold(String::new(), |mut notes, warning| {
        // Writing into a `String` cannot fail.
        let _written = write!(notes, "; note: {warning}");
        notes
    })
}

#[cfg(test)]
mod tests;
