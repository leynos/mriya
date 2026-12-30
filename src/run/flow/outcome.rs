//! Outcome composition helpers for controlled runs.
//!
//! Controlled runs report stop reasons and cleanup diagnostics beside the
//! primary failure. Grouping these builders here keeps the lifecycle code in
//! `controlled` focused on phase flow and ordering.

use super::RunTeardownError;
use crate::{
    cancel::Cancellation,
    cleanup::{CleanupFailure, CleanupReport},
    ownership::{RecoveryHint, ResourceLedger},
    run::{
        CleanupOutcome,
        ObservedRun,
        RunCleanupFailure,
        RunError,
        RunWarning,
        finish::{RunCompletion, clear_journal, collect_report_notes, finish_success},
    },
    run_control::StopReason,
    sync::RemoteCommandOutput,
};

/// Builds a stop error for `reason`.
pub(super) fn stop_error<E>(reason: StopReason, message: impl Into<String>) -> RunError<E>
where
    E: std::error::Error + 'static,
{
    RunError::Stopped {
        reason,
        message: message.into(),
    }
}

/// Inputs for wrapping cleanup diagnostics around a primary outcome.
pub(super) struct CleanupWrapper<E>
where
    E: std::error::Error + 'static,
{
    /// The primary failure that triggered cleanup.
    pub(super) primary: RunError<E>,
    /// The completed workload output, when one exists.
    pub(super) output: Option<RemoteCommandOutput>,
    /// The cleanup failure, when cleanup did not verify.
    pub(super) cleanup: Option<CleanupFailure>,
    /// Whether cleanup verified its postconditions.
    pub(super) cleanup_verified: bool,
    /// The recovery hint, when a journal was kept.
    pub(super) recovery: Option<RecoveryHint>,
    /// Notes gathered before and during teardown.
    pub(super) warnings: Vec<RunWarning>,
}

/// Wraps cleanup diagnostics around a primary outcome.
pub(super) fn cleanup_wrapper_error<E>(inputs: CleanupWrapper<E>) -> RunError<E>
where
    E: std::error::Error + 'static,
{
    RunError::Cleanup {
        failure: Box::new(RunCleanupFailure {
            primary: Some(Box::new(inputs.primary)),
            output: inputs.output,
            cleanup: inputs.cleanup,
            cleanup_verified: inputs.cleanup_verified,
            recovery: inputs.recovery,
            interrupted: false,
            signal: None,
            warnings: inputs.warnings,
        }),
    }
}

/// Inputs for composing a controlled run whose work and teardown both ended.
pub(super) struct ControlledSuccess<'a> {
    /// The run's ownership ledger.
    pub(super) ledger: &'a ResourceLedger,
    /// The completed workload and hook output.
    pub(super) observed: ObservedRun,
    /// Notes gathered before and during teardown.
    pub(super) warnings: Vec<RunWarning>,
    /// The verified cleanup report, when cleanup completed.
    pub(super) report: Option<CleanupReport>,
    /// The stop reason recorded before or during teardown.
    pub(super) stop_reason: Option<StopReason>,
}

/// Composes a run whose work completed and whose teardown ran.
pub(super) fn compose_controlled_success<E>(
    mut inputs: ControlledSuccess<'_>,
) -> Result<(ObservedRun, Vec<RunWarning>), RunError<E>>
where
    E: std::error::Error + 'static,
{
    let cleanup_report = inputs.report.take().unwrap_or_default();
    finish_after_cleanup(inputs, cleanup_report)
}

/// Finishes a run whose cleanup verified, preserving any late stop status.
fn finish_after_cleanup<E>(
    inputs: ControlledSuccess<'_>,
    cleanup_report: CleanupReport,
) -> Result<(ObservedRun, Vec<RunWarning>), RunError<E>>
where
    E: std::error::Error + 'static,
{
    let ControlledSuccess {
        ledger,
        observed,
        mut warnings,
        stop_reason,
        ..
    } = inputs;
    match stop_reason {
        None => finish_success(
            ledger,
            RunCompletion { observed, warnings },
            &Cancellation::never(),
            CleanupOutcome::Completed(cleanup_report),
        ),
        Some(reason) => {
            collect_report_notes(&cleanup_report, &mut warnings);
            let kept = clear_journal(ledger, &mut warnings);
            Err(cleanup_wrapper_error(CleanupWrapper {
                primary: stop_error(
                    reason,
                    format!("run was {} while teardown ran", reason.description()),
                ),
                output: Some(observed.output),
                cleanup: None,
                cleanup_verified: true,
                recovery: kept,
                warnings,
            }))
        }
    }
}

/// Inputs for reporting a teardown failure after the workload completed.
pub(super) struct ControlledTeardownFailure<'a> {
    /// The run's ownership ledger.
    pub(super) ledger: &'a ResourceLedger,
    /// The teardown failure to report.
    pub(super) error: RunTeardownError,
    /// The completed workload output, when work finished.
    pub(super) completed: Option<ObservedRun>,
    /// Notes gathered before and during teardown.
    pub(super) warnings: Vec<RunWarning>,
    /// The stop reason recorded before or during teardown.
    pub(super) stop_reason: Option<StopReason>,
}

/// Composes a teardown failure after the workload completed.
pub(super) fn compose_controlled_teardown_failure<E>(
    inputs: ControlledTeardownFailure<'_>,
) -> RunError<E>
where
    E: std::error::Error + 'static,
{
    let ControlledTeardownFailure {
        ledger,
        error,
        completed,
        warnings,
        stop_reason,
    } = inputs;
    match error {
        RunTeardownError::Failed(failure) => {
            if let Some(reason) = stop_reason {
                return cleanup_wrapper_error(CleanupWrapper {
                    primary: stop_error(
                        reason,
                        format!("run was {} during teardown", reason.description()),
                    ),
                    output: completed.map(|observed| observed.output),
                    cleanup: Some(failure),
                    cleanup_verified: false,
                    recovery: ledger.journal_path().map(RecoveryHint::journal_kept),
                    warnings,
                });
            }
            RunError::Teardown {
                completed: completed.map(Box::new),
                source: Box::new(failure),
                warnings,
            }
        }
        RunTeardownError::Interrupted => cleanup_wrapper_error(CleanupWrapper {
            primary: stop_error(
                stop_reason.unwrap_or(StopReason::Interrupted),
                String::from("teardown was interrupted"),
            ),
            output: completed.map(|observed| observed.output),
            cleanup: None,
            cleanup_verified: false,
            recovery: ledger.journal_path().map(RecoveryHint::journal_kept),
            warnings,
        }),
    }
}

/// Keeps a stop recorded during teardown visible beside a primary failure.
///
/// When the run was stopped after the primary failure was classified, the
/// stop reason decides the exit status and the primary diagnostic is carried
/// as a warning rather than replacing the stop.
pub(super) fn stop_primary<E>(primary: RunError<E>, late_stop: Option<StopReason>) -> RunError<E>
where
    E: std::error::Error + 'static,
{
    if primary.stop_reason().is_some() {
        return primary;
    }
    let Some(reason) = late_stop else {
        return primary;
    };
    let message = primary.to_string();
    let stop = stop_error(
        reason,
        format!("run was {} during teardown", reason.description()),
    );
    match primary {
        RunError::Cleanup { mut failure } => {
            failure.warnings.push(RunWarning::StepFailedDuringSignal {
                message: format!("teardown stopped before reporting: {message}"),
            });
            failure.primary = Some(Box::new(stop));
            RunError::Cleanup { failure }
        }
        other => RunError::Cleanup {
            failure: Box::new(RunCleanupFailure {
                primary: Some(Box::new(stop)),
                output: None,
                cleanup: None,
                cleanup_verified: false,
                recovery: None,
                interrupted: false,
                signal: None,
                warnings: vec![RunWarning::StepFailedDuringSignal {
                    message: format!("the run failed before teardown decided the outcome: {other}"),
                }],
            }),
        },
    }
}

#[cfg(test)]
#[path = "outcome_tests.rs"]
mod tests;
