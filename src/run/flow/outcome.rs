//! Outcome composition for one provisioned run.
//!
//! Every exit from the run's provisioned scope passes through these helpers:
//! the cleanup outcome is derived from the scope's teardown result and the
//! primary, completed or cancelled result is composed with it. Keeping the
//! composition here lets the lifecycle entry points stay a readable list of
//! steps.

use std::fmt::Display;

use crate::{
    backend::Backend,
    cancel::Cancellation,
    cleanup::{CleanupFailure, CleanupReport},
    ownership::{RecoveryHint, ResourceLedger},
    provisioned::ProvisionedFailure,
    run::{
        CleanupOutcome,
        ObservedRun,
        RunCleanupFailure,
        RunError,
        RunOrchestrator,
        RunRecorder,
        RunWarning,
        StepFailure,
        error::TEARDOWN_FAILED_NOTE,
        finish::{
            CancelledContext,
            RunCompletion,
            RunFailureInputs,
            finish_cancelled,
            finish_failure,
            finish_success,
        },
    },
    sync::CommandRunner,
    volume::VolumeBackend,
};

/// Why one run's provisioned teardown did not verify.
///
/// The verified report is recorded separately for the successful case; this
/// type distinguishes the two ways teardown can fail so a work failure can
/// still be composed with the residue it produced.
#[derive(Debug)]
pub(super) enum RunTeardownError {
    /// Ownership-aware cleanup could not verify its postconditions.
    Failed(CleanupFailure),
    /// A second signal stopped cleanup before it finished.
    Interrupted,
}

/// A work failure with the teardown evidence gathered for it.
struct WorkFailure<BackendError>
where
    BackendError: std::error::Error + 'static,
{
    /// The failure the work closure or a cancelled create reported.
    error: StepFailure<BackendError>,
    /// The teardown result the scope reported, when it did not verify.
    teardown: Option<RunTeardownError>,
    /// The verified report, when cleanup completed.
    report: Option<CleanupReport>,
    /// Notes gathered before teardown.
    warnings: Vec<RunWarning>,
}

/// Converts the scope's teardown result into the cleanup outcome to compose.
pub(super) fn cleanup_outcome(
    teardown: Option<RunTeardownError>,
    report: Option<CleanupReport>,
) -> CleanupOutcome {
    match teardown {
        Some(RunTeardownError::Failed(failure)) => CleanupOutcome::Failed(failure),
        Some(RunTeardownError::Interrupted) => CleanupOutcome::Interrupted,
        None => CleanupOutcome::Completed(report.unwrap_or_default()),
    }
}

/// Composes a resolved work failure with the cleanup outcome it produced.
fn compose_work_failure<BackendError>(
    ledger: &ResourceLedger,
    failure: WorkFailure<BackendError>,
    cancellation: &Cancellation,
) -> RunError<BackendError>
where
    BackendError: std::error::Error + 'static,
{
    let WorkFailure {
        error,
        teardown,
        report,
        warnings,
    } = failure;
    let outcome = cleanup_outcome(teardown, report);
    compose_step_failure(StepFailureInputs {
        ledger,
        error,
        warnings,
        cancellation,
        outcome,
    })
}

/// Composes a teardown failure after the workload completed.
///
/// A cleanup failure is reported as [`RunError::Teardown`] carrying the
/// completed run, so the remote status stays visible. An interrupted cleanup
/// keeps the completed output in the structured cleanup failure.
pub(super) fn compose_teardown_failure<BackendError>(
    ledger: &ResourceLedger,
    error: RunTeardownError,
    completed: Option<ObservedRun>,
    warnings: Vec<RunWarning>,
) -> RunError<BackendError>
where
    BackendError: std::error::Error + 'static,
{
    match error {
        RunTeardownError::Failed(failure) => RunError::Teardown {
            completed: completed.map(Box::new),
            source: Box::new(failure),
            warnings,
        },
        RunTeardownError::Interrupted => RunError::Cleanup {
            failure: Box::new(RunCleanupFailure {
                primary: None,
                output: completed.map(|observed| observed.output),
                cleanup: None,
                cleanup_verified: false,
                recovery: ledger.journal_path().map(RecoveryHint::journal_kept),
                interrupted: true,
                signal: None,
                warnings,
            }),
        },
    }
}

/// The inputs one step failure needs to compose its outcome.
pub(super) struct StepFailureInputs<'a, BackendError>
where
    BackendError: std::error::Error + 'static,
{
    /// The run's ownership ledger.
    pub(super) ledger: &'a ResourceLedger,
    /// The failure the step sequence reported.
    pub(super) error: StepFailure<BackendError>,
    /// Notes gathered before teardown.
    pub(super) warnings: Vec<RunWarning>,
    /// The run's cancellation view.
    pub(super) cancellation: &'a Cancellation,
    /// How ownership-aware cleanup ended.
    pub(super) outcome: CleanupOutcome,
}

/// Composes a step failure with the cleanup outcome.
///
/// The step failure was classified before teardown started, so a signal that
/// arrives during cleanup cannot turn an earlier step error into a
/// cancellation. A failure classified as cancelled while the signal was
/// active is reported as an interruption, with the error preserved as the
/// cancellation's primary when cleanup failed and as a note when cleanup
/// verified.
pub(super) fn compose_step_failure<BackendError>(
    inputs: StepFailureInputs<'_, BackendError>,
) -> RunError<BackendError>
where
    BackendError: std::error::Error + 'static,
{
    let StepFailureInputs {
        ledger,
        error,
        warnings,
        cancellation,
        outcome,
    } = inputs;
    match error {
        StepFailure::Cancelled => finish_cancelled(
            ledger,
            CancelledContext {
                primary: None,
                warnings,
            },
            cancellation,
            outcome,
        ),
        StepFailure::CancelledWithPrimary(primary) => finish_cancelled(
            ledger,
            CancelledContext {
                primary: Some(primary),
                warnings,
            },
            cancellation,
            outcome,
        ),
        StepFailure::Error(primary) => finish_failure(
            ledger,
            RunFailureInputs { primary, warnings },
            cancellation,
            outcome,
        ),
    }
}

/// Everything one provisioned scope produced plus the evidence to compose it.
pub(super) struct OwnedScopeOutcome<'a, BackendError>
where
    BackendError: std::error::Error + 'static,
{
    /// The run's ownership ledger.
    pub(super) ledger: &'a ResourceLedger,
    /// The caller's cancellation view.
    pub(super) cancellation: &'a Cancellation,
    /// The verified cleanup report, when cleanup completed.
    pub(super) report: Option<CleanupReport>,
    /// Notes gathered before teardown.
    pub(super) warnings: Vec<RunWarning>,
    /// What the provisioned scope produced.
    pub(super) scope: Result<
        ObservedRun,
        ProvisionedFailure<ObservedRun, StepFailure<BackendError>, RunTeardownError>,
    >,
}

impl<B, R> RunOrchestrator<B, R>
where
    B: Backend + VolumeBackend,
    B::Error: Display + Send + Sync + std::error::Error + 'static,
    R: CommandRunner,
{
    /// Records the teardown result and composes the run's final outcome.
    pub(super) fn finish_owned_scope(
        &self,
        outcome: OwnedScopeOutcome<'_, B::Error>,
        recorder: Option<&mut RunRecorder<'_>>,
    ) -> Result<(ObservedRun, Vec<RunWarning>), RunError<B::Error>> {
        let OwnedScopeOutcome {
            ledger,
            cancellation,
            report,
            warnings,
            scope,
        } = outcome;
        if let Some(active) = recorder {
            let teardown_succeeded = match &scope {
                Ok(_) => true,
                Err(ProvisionedFailure::WorkFailed {
                    teardown: teardown_result,
                    ..
                }) => teardown_result.is_none(),
                Err(ProvisionedFailure::TeardownFailed { .. }) => false,
            };
            let note = (!teardown_succeeded).then(|| String::from(TEARDOWN_FAILED_NOTE));
            active.record_teardown(teardown_succeeded, note, self.clock.as_ref());
        }
        match scope {
            Ok(observed) => finish_success(
                ledger,
                RunCompletion { observed, warnings },
                cancellation,
                cleanup_outcome(None, report),
            ),
            Err(ProvisionedFailure::WorkFailed {
                error,
                teardown: teardown_result,
            }) => Err(compose_work_failure(
                ledger,
                WorkFailure {
                    error,
                    teardown: teardown_result,
                    report,
                    warnings,
                },
                cancellation,
            )),
            Err(ProvisionedFailure::TeardownFailed { completed, error }) => Err(
                compose_teardown_failure(ledger, error, Some(completed), warnings),
            ),
        }
    }
}
