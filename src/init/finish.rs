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
    outcome::{after_volume, clear_journal, interrupted_note, journal_note},
};
use crate::{
    backend::Backend,
    cancel::{Cancellation, Signal},
    config_store::ConfigWriter,
    ownership::ResourceLedger,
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
        let warnings = self.cleanup_retained(context, volume).await?;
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
                // Nothing was recorded as owned, so the journal is settled.
                ledger.clear_journal().ok();
                InitError::Volume(primary)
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
            // The volume is gone and the formatter instance with it, so
            // the journal has nothing left to replay.
            ledger.clear_journal().ok();
            after_volume(
                primary,
                volume,
                format!(
                    "the new volume {volume_id} in zone {zone} was deleted",
                    volume_id = volume.id,
                    zone = volume.zone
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
            "{signal_name} received; {state}{journal_note}",
            signal_name = signal.as_str(),
            journal_note = journal_note(journal.as_deref())
        ),
        signal,
        cleanup: cleanup_failure,
        journal,
    }
}

#[cfg(test)]
mod tests {
    //! Unit tests for the failure and cancellation cleanup outcomes.

    use super::*;
    use crate::{
        cleanup::{CleanupFailure, CleanupReport},
        init::retain::tests::{
            CleanupMode,
            FakeBackend,
            FakeError,
            FakeWriter,
            orchestrator,
            request,
            volume,
        },
    };

    fn context<'a>(
        request: &'a InitRequest,
        ledger: &'a ResourceLedger,
        cancellation: &'a Cancellation,
    ) -> InitContext<'a> {
        InitContext {
            request,
            ledger,
            cancellation,
        }
    }

    /// A cleanup outcome that could not verify its postconditions.
    fn unverified_cleanup() -> CleanupFailure {
        let mut failure = CleanupFailure::new();
        failure.add_cause("cleanup denied");
        failure
    }

    #[test]
    fn a_failure_after_the_volume_notes_that_it_was_deleted() {
        let request = request();
        let ledger = ResourceLedger::in_memory(crate::ownership::AllocationScope::new(
            "fr-par-1", "project",
        ));
        let cancellation = Cancellation::never();
        let context = context(&request, &ledger, &cancellation);

        let error = finish_failure_after_volume(
            &context,
            &volume(),
            InitError::Volume(FakeError),
            CleanupOutcome::Completed(CleanupReport::default()),
        );

        let rendered = error.to_string();
        assert!(rendered.contains("was deleted"), "{rendered}");
        assert_eq!(error.kind(), InitErrorKind::Volume);
    }

    #[test]
    fn a_failure_with_an_unverified_cleanup_keeps_the_residual_note() {
        let request = request();
        let ledger = ResourceLedger::in_memory(crate::ownership::AllocationScope::new(
            "fr-par-1", "project",
        ));
        let cancellation = Cancellation::never();
        let context = context(&request, &ledger, &cancellation);

        let error = finish_failure_after_volume(
            &context,
            &volume(),
            InitError::Volume(FakeError),
            CleanupOutcome::Failed(unverified_cleanup()),
        );

        let rendered = error.to_string();
        assert!(rendered.contains("may remain"), "{rendered}");
        assert!(rendered.contains("cleanup failed"), "{rendered}");
        assert_eq!(error.kind(), InitErrorKind::Volume);
    }

    #[tokio::test]
    async fn a_failure_before_the_volume_is_reported_unchanged() {
        let backend = FakeBackend::new(CleanupMode::Completed);
        let orchestrator = orchestrator(backend, FakeWriter::new(false));
        let request = request();
        let ledger = ResourceLedger::in_memory(crate::ownership::AllocationScope::new(
            "fr-par-1", "project",
        ));
        let cancellation = Cancellation::never();
        let context = context(&request, &ledger, &cancellation);

        let error = orchestrator
            .finish_failure_without_volume(&context, FakeError)
            .await;

        assert!(matches!(error, InitError::Volume(FakeError)), "{error:?}");
    }

    #[tokio::test]
    async fn a_failure_before_the_volume_with_a_failed_cleanup_names_the_allocation() {
        let backend = FakeBackend::new(CleanupMode::Failed);
        let orchestrator = orchestrator(backend, FakeWriter::new(false));
        let request = request();
        let ledger = ResourceLedger::in_memory(crate::ownership::AllocationScope::new(
            "fr-par-1", "project",
        ));
        let cancellation = Cancellation::never();
        let context = context(&request, &ledger, &cancellation);

        let error = orchestrator
            .finish_failure_without_volume(&context, FakeError)
            .await;

        let rendered = error.to_string();
        assert!(rendered.contains("may remain"), "{rendered}");
    }

    #[tokio::test]
    async fn an_interrupted_initialization_reports_the_signal() {
        let backend = FakeBackend::new(CleanupMode::Completed);
        let orchestrator = orchestrator(backend, FakeWriter::new(false));
        let request = request();
        let ledger = ResourceLedger::in_memory(crate::ownership::AllocationScope::new(
            "fr-par-1", "project",
        ));
        let (handle, cancellation) = crate::CancelHandle::channel();
        handle.cancel(Signal::Interrupt);
        let context = context(&request, &ledger, &cancellation);

        let error = orchestrator.finish_cancelled(&context).await;

        let rendered = error.to_string();
        assert!(rendered.contains("SIGINT"), "{rendered}");
        assert!(rendered.contains("cleaned up"), "{rendered}");
    }
}
