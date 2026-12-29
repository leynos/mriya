//! Uncontrolled run orchestration without a shared run control.

use std::{fmt::Display, sync::Mutex};

use super::{
    RunScopeState,
    RunTeardownError,
    TeardownHandle,
    WorkFailure,
    cleanup_outcome,
    compose_work_failure,
    lock_state,
    steps::{RunPhase, compose_teardown_failure},
    take_report,
};
use crate::{
    backend::{Backend, InstanceHandle},
    cancel::until_cancelled,
    provisioned::{self, ProvisionedFailure, TeardownCause},
    run::{
        ObservedRun,
        RunError,
        RunInputs,
        RunOrchestrator,
        RunWarning,
        StepFailure,
        finish::{RunCompletion, finish_success},
    },
    sync::CommandRunner,
    volume::VolumeBackend,
};

impl<B, R> RunOrchestrator<B, R>
where
    B: Backend + VolumeBackend,
    B::Error: Display + Send + Sync + std::error::Error + 'static,
    R: CommandRunner,
{
    /// Runs the workflow without a shared run control.
    pub(super) async fn execute_uncontrolled_observed(
        &self,
        inputs: RunInputs<'_>,
    ) -> Result<(ObservedRun, Vec<RunWarning>), RunError<B::Error>> {
        let RunInputs {
            request,
            ledger,
            source,
            remote_command,
            cancellation,
        } = inputs;
        let handle = self.create_instance(request, ledger, cancellation).await?;

        let state = Mutex::new(RunScopeState::default());
        let report = Mutex::new(None);
        let work = async |instance: &InstanceHandle| -> Result<ObservedRun, StepFailure<B::Error>> {
            let networking = until_cancelled(self.wait_for_ready(instance), cancellation)
                .await
                .transpose()
                .map_err(|error| StepFailure::Error(error).classify(cancellation))?
                .ok_or(StepFailure::Cancelled)?;
            lock_state(&state).networking = Some(networking.clone());
            let phase = RunPhase {
                networking: &networking,
                request,
                source,
                remote_command,
            };
            self.prepare_and_run(&phase, cancellation)
                .await
                .map_err(|failure| failure.classify(cancellation))
        };
        let teardown = async |_instance: TeardownHandle,
                              _cause: TeardownCause|
               -> Result<(), RunTeardownError> {
            let networking = lock_state(&state).networking.clone();
            let mut warnings = self.release_cache_until(request, networking.as_ref(), None);
            let result = self.teardown_step(ledger, cancellation, &report).await;
            lock_state(&state).warnings.append(&mut warnings);
            result
        };

        let scope = provisioned::with_provisioned(handle, work, teardown).await;
        let warnings = std::mem::take(&mut lock_state(&state).warnings);
        let verified_report = take_report(&report);
        match scope {
            Ok(observed) => finish_success(
                ledger,
                RunCompletion { observed, warnings },
                cancellation,
                cleanup_outcome(None, verified_report),
            ),
            Err(ProvisionedFailure::WorkFailed {
                error,
                teardown: teardown_result,
            }) => Err(compose_work_failure(
                ledger,
                WorkFailure {
                    error,
                    teardown: teardown_result,
                    report: verified_report,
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
