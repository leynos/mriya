//! Allocation and provisioned-scope helpers for controlled runs.
//!
//! The controlled lifecycle keeps allocation and teardown single-owner: the
//! helpers here allocate under the shared run control and wrap the provisioned
//! scope so every exit still funnels through ownership-aware cleanup.

use std::{fmt::Display, sync::Mutex, time::Instant};

use super::{
    RunScopeState,
    RunTeardownError,
    TeardownHandle,
    lock_state,
    outcome::stop_error,
    steps::RunPhase,
    take_report,
};
use crate::{
    backend::{Backend, InstanceHandle, InstanceRequest},
    bench::record::PhaseKind,
    cancel::Cancellation,
    cleanup::CleanupReport,
    ownership::ResourceLedger,
    provisioned::{self, ProvisionedFailure, TeardownCause},
    run::{ObservedRun, RunError, RunOrchestrator, RunWarning, StepFailure},
    run_control::RunControl,
    sync::{CommandRunner, WorkspaceSource},
    volume::VolumeBackend,
};

/// Inputs for running the controlled provisioned scope.
pub(super) struct ControlledScopeInputs<'a> {
    /// The allocated instance handle.
    pub(super) handle: InstanceHandle,
    /// The request that created it.
    pub(super) request: &'a InstanceRequest,
    /// The run's ownership ledger.
    pub(super) ledger: &'a ResourceLedger,
    /// The workspace to synchronize.
    pub(super) source: WorkspaceSource<'a>,
    /// The command to execute on the host.
    pub(super) remote_command: &'a str,
    /// The legacy cancellation view, which is never cancelled.
    pub(super) cancellation: &'a Cancellation,
}

/// What the provisioned scope produced before outcome composition.
pub(super) struct ControlledScopeResult<E>
where
    E: std::error::Error + 'static,
{
    /// The scope result.
    pub(super) scope:
        Result<ObservedRun, ProvisionedFailure<ObservedRun, StepFailure<E>, RunTeardownError>>,
    /// Notes gathered before teardown.
    pub(super) warnings: Vec<RunWarning>,
    /// The verified cleanup report, when cleanup completed.
    pub(super) report: Option<CleanupReport>,
}

/// Inputs for settling a controlled run whose allocation failed.
pub(super) struct AllocationFailure<'a, E>
where
    E: std::error::Error + 'static,
{
    /// The run's ownership ledger.
    pub(super) ledger: &'a ResourceLedger,
    /// The allocation failure to report.
    pub(super) primary: RunError<E>,
    /// The shared run control observing a stop during teardown.
    pub(super) control: &'a RunControl,
    /// The legacy cancellation view, which is never cancelled.
    pub(super) cancellation: &'a Cancellation,
}

impl<B, R> RunOrchestrator<B, R>
where
    B: Backend + VolumeBackend,
    B::Error: Display + Send + Sync + std::error::Error + 'static,
    R: CommandRunner,
{
    /// Allocates the instance under the shared control, recording it on success.
    pub(super) async fn allocate_controlled(
        &self,
        request: &InstanceRequest,
        ledger: &ResourceLedger,
        control: &RunControl,
    ) -> Result<InstanceHandle, RunError<B::Error>> {
        match self
            .observe_async(PhaseKind::Allocate, self.backend.create(request, ledger))
            .await
        {
            Ok(handle) => {
                self.report_created(&handle, request);
                Ok(handle)
            }
            Err(error) => Err(control.poll_stop().map_or_else(
                || RunError::provision(error),
                |reason| {
                    stop_error(
                        reason,
                        format!("run stopped during allocation because the run was {reason}"),
                    )
                },
            )),
        }
    }

    /// Runs the provisioned scope for a controlled run.
    pub(super) async fn run_controlled_scope(
        &self,
        inputs: ControlledScopeInputs<'_>,
    ) -> ControlledScopeResult<B::Error> {
        let ControlledScopeInputs {
            handle,
            request,
            ledger,
            source,
            remote_command,
            cancellation,
        } = inputs;
        let state = Mutex::new(RunScopeState::default());
        let report = Mutex::new(None);
        let work = async |instance: &InstanceHandle| -> Result<ObservedRun, StepFailure<B::Error>> {
            self.check_control()?;
            let networking = self
                .wait_for_ready(instance)
                .await
                .map_err(StepFailure::Error)?;
            self.check_control()?;
            lock_state(&state).networking = Some(networking.clone());
            let phase = RunPhase {
                networking: &networking,
                request,
                source,
                remote_command,
            };
            self.prepare_and_run(&phase, cancellation).await
        };
        let teardown = async |_instance: TeardownHandle,
                              _cause: TeardownCause|
               -> Result<(), RunTeardownError> {
            let deadline = self.teardown_budget.map(|budget| Instant::now() + budget);
            let networking = lock_state(&state).networking.clone();
            let mut warnings = self.release_cache_until(request, networking.as_ref(), deadline);
            let result = self
                .teardown_step_controlled(ledger, &report, deadline)
                .await;
            lock_state(&state).warnings.append(&mut warnings);
            result
        };
        let scope = provisioned::with_provisioned(handle, work, teardown).await;
        let warnings = std::mem::take(&mut lock_state(&state).warnings);
        let verified_report = take_report(&report);
        ControlledScopeResult {
            scope,
            warnings,
            report: verified_report,
        }
    }
}
