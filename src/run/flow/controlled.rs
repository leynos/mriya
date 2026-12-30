//! The controlled run lifecycle used by `mriya run`.
//!
//! A controlled run executes under a shared [`RunControl`]. It never cancels a
//! lifecycle future by dropping it: allocation, readiness, and teardown are
//! awaited to a typed outcome, and the stop reason decides whether the run
//! proceeds past each phase boundary. Every exit still passes through the
//! single provisioned teardown scope so ownership-aware cleanup runs once.

use std::{fmt::Display, sync::Mutex, time::Instant};

use super::{
    RunTeardownError,
    WorkFailure,
    compose_work_failure,
    controlled_allocation::{AllocationFailure, ControlledScopeInputs},
    outcome::{
        ControlledSuccess,
        ControlledTeardownFailure,
        compose_controlled_success,
        compose_controlled_teardown_failure,
        stop_error,
        stop_primary,
    },
};
use crate::{
    backend::Backend,
    bench::{observe::Observation, record::PhaseKind},
    cancel::Cancellation,
    cleanup::CleanupReport,
    ownership::ResourceLedger,
    provisioned::ProvisionedFailure,
    run::{
        CleanupOutcome,
        ObservedRun,
        RunError,
        RunInputs,
        RunOrchestrator,
        RunWarning,
        StepFailure,
        finish::{RunFailureInputs, finish_failure},
    },
    run_control::{RunControl, StopReason},
    sync::CommandRunner,
    volume::VolumeBackend,
};

/// Everything needed to resolve a controlled scope into a run outcome.
struct ControlledResolution<'a, E>
where
    E: std::error::Error + 'static,
{
    /// The run's ownership ledger.
    ledger: &'a ResourceLedger,
    /// What the provisioned scope produced.
    scope: Result<ObservedRun, ProvisionedFailure<ObservedRun, StepFailure<E>, RunTeardownError>>,
    /// Notes gathered before teardown.
    warnings: Vec<RunWarning>,
    /// The verified cleanup report, when cleanup completed.
    report: Option<CleanupReport>,
    /// The stop reason recorded before or during teardown.
    stop_reason: Option<StopReason>,
    /// The legacy cancellation view, which is never cancelled.
    cancellation: &'a Cancellation,
}

impl<B, R> RunOrchestrator<B, R>
where
    B: Backend + VolumeBackend,
    B::Error: Display + Send + Sync + std::error::Error + 'static,
    R: CommandRunner,
{
    /// Runs the workflow under the installed shared run control.
    pub(super) async fn execute_controlled_observed(
        &self,
        inputs: RunInputs<'_>,
        control: &RunControl,
    ) -> Result<(ObservedRun, Vec<RunWarning>), RunError<B::Error>> {
        let RunInputs {
            request,
            ledger,
            source,
            remote_command,
            ..
        } = inputs;
        let legacy_cancellation = Cancellation::never();

        if let Some(reason) = control.poll_stop() {
            return Err(stop_error(
                reason,
                format!("run stopped before allocation because the run was {reason}"),
            ));
        }

        let handle = match self.allocate_controlled(request, ledger, control).await {
            Ok(handle) => handle,
            Err(primary) => {
                return self
                    .finish_allocation_failure(AllocationFailure {
                        ledger,
                        primary,
                        control,
                        cancellation: &legacy_cancellation,
                    })
                    .await;
            }
        };

        let outcome = self
            .run_controlled_scope(ControlledScopeInputs {
                handle,
                request,
                ledger,
                source,
                remote_command,
                cancellation: &legacy_cancellation,
            })
            .await;
        resolve_controlled_scope(ControlledResolution {
            ledger,
            scope: outcome.scope,
            warnings: outcome.warnings,
            report: outcome.report,
            stop_reason: control.stop_reason(),
            cancellation: &legacy_cancellation,
        })
    }

    /// Runs teardown after an allocation failure and settles the outcome.
    ///
    /// A stop recorded before or during teardown decides the exit status while
    /// the primary failure stays visible as a warning.
    async fn finish_allocation_failure(
        &self,
        failure: AllocationFailure<'_, B::Error>,
    ) -> Result<(ObservedRun, Vec<RunWarning>), RunError<B::Error>> {
        let AllocationFailure {
            ledger,
            primary,
            control,
            cancellation,
        } = failure;
        let deadline = self.teardown_budget.map(|budget| Instant::now() + budget);
        let outcome = self.cleanup_controlled(ledger, deadline).await;
        let (reported, warnings) = match control.poll_stop() {
            Some(reason) => {
                let message = primary.to_string();
                (
                    stop_error(
                        reason,
                        format!("run was {} during teardown", reason.description()),
                    ),
                    vec![RunWarning::StepFailedDuringSignal {
                        message: format!(
                            "the run failed before teardown decided the outcome: {message}"
                        ),
                    }],
                )
            }
            None => (primary, Vec::new()),
        };
        Err(finish_failure(
            ledger,
            RunFailureInputs {
                primary: reported,
                warnings,
            },
            cancellation,
            outcome,
        ))
    }

    /// Runs ownership-aware cleanup with the separate teardown budget.
    pub(super) async fn cleanup_controlled(
        &self,
        ledger: &ResourceLedger,
        deadline: Option<Instant>,
    ) -> CleanupOutcome {
        self.observer
            .observe(Observation::PhaseStarted(PhaseKind::Teardown));
        let started = Instant::now();
        let outcome = match self.backend.cleanup_until(ledger, deadline).await {
            Ok(report) => CleanupOutcome::Completed(report),
            Err(error) => CleanupOutcome::Failed(error),
        };
        self.observer.observe(Observation::PhaseFinished {
            phase: PhaseKind::Teardown,
            duration: started.elapsed(),
            succeeded: matches!(outcome, CleanupOutcome::Completed(_)),
        });
        outcome
    }

    /// Runs cleanup as one controlled provisioned teardown step.
    pub(super) async fn teardown_step_controlled(
        &self,
        ledger: &ResourceLedger,
        report: &Mutex<Option<CleanupReport>>,
        deadline: Option<Instant>,
    ) -> Result<(), RunTeardownError> {
        match self.cleanup_controlled(ledger, deadline).await {
            CleanupOutcome::Completed(value) => {
                *report
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(value);
                Ok(())
            }
            CleanupOutcome::Failed(failure) => Err(RunTeardownError::Failed(failure)),
            CleanupOutcome::Interrupted => Err(RunTeardownError::Interrupted),
        }
    }

    /// Returns a stopped-run error when the control recorded a stop.
    pub(super) fn check_control(&self) -> Result<(), StepFailure<B::Error>> {
        self.control
            .as_ref()
            .and_then(RunControl::poll_stop)
            .map_or(Ok(()), |reason| {
                Err(StepFailure::Error(stop_error(
                    reason,
                    format!("run stopped because the run was {reason}"),
                )))
            })
    }
}

/// Resolves a controlled provisioned scope into a run outcome.
fn resolve_controlled_scope<E>(
    resolution: ControlledResolution<'_, E>,
) -> Result<(ObservedRun, Vec<RunWarning>), RunError<E>>
where
    E: std::error::Error + 'static,
{
    let ControlledResolution {
        ledger,
        scope,
        warnings,
        report,
        stop_reason,
        cancellation,
    } = resolution;
    match scope {
        Ok(observed) => compose_controlled_success(ControlledSuccess {
            ledger,
            observed,
            warnings,
            report,
            stop_reason,
        }),
        Err(ProvisionedFailure::WorkFailed {
            error,
            teardown: teardown_result,
        }) => {
            let resolved_error = match error {
                StepFailure::Cancelled => StepFailure::Error(stop_error(
                    stop_reason.unwrap_or(StopReason::Interrupted),
                    String::from("run was stopped before the phase completed"),
                )),
                StepFailure::Error(primary) | StepFailure::CancelledWithPrimary(primary) => {
                    StepFailure::Error(stop_primary(primary, stop_reason))
                }
            };
            Err(compose_work_failure(
                ledger,
                WorkFailure {
                    error: resolved_error,
                    teardown: teardown_result,
                    report,
                    warnings,
                },
                cancellation,
            ))
        }
        Err(ProvisionedFailure::TeardownFailed { completed, error }) => Err(
            compose_controlled_teardown_failure::<E>(ControlledTeardownFailure {
                ledger,
                error,
                completed: Some(completed),
                warnings,
                stop_reason,
            }),
        ),
    }
}
