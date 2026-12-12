//! Cleanup and outcome composition for the init orchestrator.
//!
//! Initialization has one cleanup path and three outcomes: the volume was
//! deleted before formatting, the volume was retained and its identifier is in
//! configuration, or the volume was retained and must be recovered by
//! identifier. Each outcome keeps the primary failure and reports what happened
//! to the volume.

use std::fmt::Display;

use super::{
    CleanupOutcome,
    InitError,
    InitErrorKind,
    InitOrchestrator,
    InitOutcome,
    InitRequest,
    outcome::{
        after_volume,
        clear_journal,
        interrupted_note,
        journal_note,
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
    ownership::{ClearOutcome, ResourceKind, ResourceLedger},
    sync::CommandRunner,
    volume::{VolumeBackend, VolumeHandle},
};

/// Describes a recovery journal left behind after cleanup, or an empty string.
fn journal_residue_note(ledger: &ResourceLedger) -> String {
    match ledger.clear_journal() {
        Ok(ClearOutcome::Cleared) => String::new(),
        Ok(ClearOutcome::KeptUnknownOutcome) => format!(
            "; an allocation outcome is unknown, so the recovery journal{note} is kept; \
             run `mriya recover` to reconcile it",
            note = journal_location(ledger)
        ),
        Err(error) => format!(
            "; the recovery journal{note} could not be removed: {message}",
            note = journal_location(ledger),
            message = error.message
        ),
    }
}

/// Renders the journal's path as a message suffix, when it has one.
fn journal_location(ledger: &ResourceLedger) -> String {
    ledger
        .journal_path()
        .map_or_else(String::new, |path| format!(" at {path}"))
}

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
                    interrupted_note(ledger),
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
            ledger,
            cancellation,
            ..
        } = *context;
        match self.cleanup(ledger, cancellation).await {
            CleanupOutcome::Completed(_) => {
                // Nothing was recorded as owned, so the journal is settled
                // unless the unknown-outcome flag or a removal failure keeps
                // it. That residue must reach the operator: recovery needs the
                // tag to reconcile the provider.
                let residue = journal_residue_note(ledger);
                if residue.is_empty() {
                    return InitError::Volume(primary);
                }
                let kind = InitErrorKind::Volume;
                InitError::AfterVolume {
                    primary: InitError::<B::Error>::Volume(primary).to_string(),
                    kind,
                    cause: None,
                    volume_id: String::from("unknown"),
                    zone: ledger.scope().zone,
                    note: format!("the allocation was cleaned up{residue}"),
                    cleanup: None,
                }
            }
            CleanupOutcome::Failed(failure) => {
                let kind = InitErrorKind::Volume;
                InitError::AfterVolume {
                    primary: InitError::<B::Error>::Volume(primary).to_string(),
                    kind,
                    cause: None,
                    volume_id: String::from("unknown"),
                    zone: ledger.scope().zone,
                    note: format!("cleanup failed and the allocation may remain: {failure}"),
                    cleanup: Some(Box::new(failure)),
                }
            }
            CleanupOutcome::Interrupted => {
                let kind = InitErrorKind::Volume;
                InitError::AfterVolume {
                    primary: InitError::<B::Error>::Volume(primary).to_string(),
                    kind,
                    cause: None,
                    volume_id: String::from("unknown"),
                    zone: ledger.scope().zone,
                    note: interrupted_note(ledger),
                    cleanup: None,
                }
            }
        }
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
    let InitContext { ledger, .. } = *context;
    match outcome {
        CleanupOutcome::Completed(_) => {
            // The formatter instance and any owned volume are gone, so the
            // journal has nothing left to replay unless the unknown-outcome
            // flag or a removal failure keeps it.
            let residue = journal_residue_note(ledger);
            // A work failure after the format marker was set promotes the
            // volume to retained before cleanup runs, so cleanup verifies it
            // as preserved rather than deleting it. The note must say which
            // happened.
            let note = if ledger
                .find(ResourceKind::InstanceVolume, &volume.id)
                .is_some_and(|entry| !entry.is_deletable())
            {
                retained_note(&volume.id)
            } else {
                format!(
                    "the new volume {volume_id} in zone {zone} was deleted",
                    volume_id = volume.id,
                    zone = volume.zone
                )
            };
            after_volume(primary, volume, format!("{note}{residue}"), None)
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
        CleanupOutcome::Interrupted => {
            after_volume(primary, volume, interrupted_note(ledger), None)
        }
    }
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
        ledger,
        cancellation,
        ..
    } = *context;
    let signal = cancellation.signal().unwrap_or(Signal::Interrupt);
    let mut journal = ledger.journal_path();
    let mut cleanup_failure = None;
    let mut warnings = Vec::new();
    let state = match outcome {
        CleanupOutcome::Completed(report) => {
            warnings.extend(report.warnings);
            // Owned resources are gone, so a journal with nothing left to
            // recover must not keep warning the operator.
            journal = clear_journal(ledger, &mut warnings);
            String::from("provisioned resources were cleaned up")
        }
        CleanupOutcome::Failed(failure) => {
            let message = format!("ownership-aware cleanup did not complete: {failure}");
            cleanup_failure = Some(Box::new(failure));
            message
        }
        CleanupOutcome::Interrupted => {
            String::from("cleanup was interrupted; run `mriya recover` to finish it")
        }
    };
    InitError::Cancelled {
        message: format!(
            "{signal_name} received; {state}{retained}{journal_note}",
            signal_name = signal.as_str(),
            retained = retained_volume_note(ledger),
            journal_note = journal_note(journal.as_deref())
        ),
        signal,
        cleanup: cleanup_failure,
        journal,
    }
}

#[cfg(test)]
mod tests;
