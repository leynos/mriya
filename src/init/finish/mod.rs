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
    InitCancelState,
    InitCancellation,
    InitError,
    InitNote,
    InitOrchestrator,
    InitOutcome,
    InitRequest,
    InitWarning,
    failure::{after_unknown_volume, after_volume},
    outcome::{
        clear_journal,
        interrupted_recovery,
        journal_residue,
        recovery_hint,
        retained_volume_recovery,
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
                let note = InitNote::RetainedCleanupUnverified {
                    volume_id: volume.id.clone(),
                    failure: failure.clone(),
                };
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
                    InitNote::Recovery(interrupted_recovery(ledger, Some(&volume.id))),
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
            let residue = journal_residue(ledger, configured);
            if residue.is_none() && report.warnings.is_empty() {
                return InitError::Volume(primary);
            }
            after_unknown_volume(
                primary,
                ledger,
                InitNote::AllocationCleanedUp {
                    residue,
                    warnings: report_warnings(&report.warnings),
                },
                None,
            )
        }
        CleanupOutcome::Failed(failure) => {
            let note = InitNote::AllocationMayRemain {
                failure: failure.clone(),
            };
            after_unknown_volume(primary, ledger, note, Some(failure))
        }
        CleanupOutcome::Interrupted => after_unknown_volume(
            primary,
            ledger,
            InitNote::Recovery(interrupted_recovery(ledger, None)),
            None,
        ),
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
            let residue = journal_residue(ledger, request.configured_volume_id());
            let warnings = report_warnings(&report.warnings);
            // A work failure after the format marker was set promotes the
            // volume to retained before cleanup runs, so cleanup verifies it
            // as preserved rather than deleting it. The note must say which
            // happened.
            let note = if retained_volume_id(ledger, volume).is_some() {
                InitNote::VolumeRetained {
                    volume_id: volume.id.clone(),
                    residue,
                    warnings,
                }
            } else {
                InitNote::VolumeDeleted {
                    volume_id: volume.id.clone(),
                    zone: volume.zone.clone(),
                    residue,
                    warnings,
                }
            };
            // Keep the completed cleanup's warnings on this path too, so a
            // work failure that is not the cleanup's own cause still carries
            // every cleanup diagnostic.
            after_volume(primary, volume, note, None)
        }
        CleanupOutcome::Failed(failure) => {
            let note = InitNote::VolumeMayRemain {
                volume_id: volume.id.clone(),
                zone: volume.zone.clone(),
                failure: failure.clone(),
            };
            after_volume(primary, volume, note, Some(failure))
        }
        CleanupOutcome::Interrupted => after_volume(
            primary,
            volume,
            InitNote::Recovery(interrupted_recovery(
                ledger,
                retained_volume_id(ledger, volume),
            )),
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
    let mut warnings: Vec<InitWarning> = Vec::new();
    let state = match outcome {
        CleanupOutcome::Completed(report) => {
            warnings.extend(report.warnings.into_iter().map(InitWarning::Cleanup));
            // Owned resources are gone, so a journal with nothing left to
            // recover must not keep warning the operator. A retained volume
            // configuration does not name still needs its journal.
            recovery = clear_journal(ledger, request.configured_volume_id(), &mut warnings);
            InitCancelState::CleanedUp {
                journal_kept: recovery.is_some(),
            }
        }
        CleanupOutcome::Failed(failure) => {
            cleanup_failure = Some(Box::new(failure.clone()));
            InitCancelState::CleanupFailed(failure)
        }
        CleanupOutcome::Interrupted => {
            recovery = recovery_hint(ledger);
            InitCancelState::Interrupted {
                journal: ledger.journal_path(),
            }
        }
    };
    InitError::Cancelled {
        message: Box::new(InitCancellation::AfterCleanup {
            signal,
            state,
            retained: retained_volume_recovery(ledger),
            warnings,
        }),
        signal,
        cleanup: cleanup_failure,
        recovery,
    }
}

/// Maps cleanup report warnings into typed init warnings.
fn report_warnings(warnings: &[String]) -> Vec<InitWarning> {
    warnings.iter().cloned().map(InitWarning::Cleanup).collect()
}

#[cfg(test)]
mod tests;
