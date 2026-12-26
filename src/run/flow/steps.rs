//! The individual run steps: create, phase sequence, and teardown.
//!
//! Each step returns to the single top-level exit, which runs the run's
//! ownership-aware cleanup from the ledger exactly once. Keeping the steps in
//! their own module leaves the orchestration entry points beside the types
//! they compose.

use std::{
    fmt::Display,
    sync::{Mutex, PoisonError},
};

use super::{RunTeardownError, cleanup_outcome, take_report};
use crate::{
    backend::{Backend, InstanceHandle, InstanceNetworking, InstanceRequest},
    cancel::{Cancellation, until_cancelled},
    cleanup::CleanupReport,
    ownership::{RecoveryHint, ResourceLedger},
    provisioned::{self, ProvisionedFailure},
    run::{
        CleanupOutcome,
        ObservedRun,
        RunCleanupFailure,
        RunError,
        RunInputs,
        RunOrchestrator,
        RunWarning,
        StepFailure,
        finish::{CancelledContext, RunFailureInputs, finish_cancelled, finish_failure},
        support::check_cancelled,
    },
    sync::{CommandRunner, WorkspaceSource},
    volume::VolumeBackend,
};

impl<B, R> RunOrchestrator<B, R>
where
    B: Backend + VolumeBackend,
    B::Error: Display + Send + Sync + std::error::Error + 'static,
    R: CommandRunner,
{
    /// Creates the instance and reports it, cleaning up when creation fails.
    ///
    /// The create may have succeeded after a cancelled future was dropped, so
    /// a cancellation marks the outcome unknown before cleanup. A failed create
    /// still runs ownership-aware cleanup because the backend records every
    /// resource the provider confirmed, including on its error path.
    pub(super) async fn create_instance(
        &self,
        request: &InstanceRequest,
        ledger: &ResourceLedger,
        cancellation: &Cancellation,
    ) -> Result<InstanceHandle, RunError<B::Error>> {
        self.check_ssh_access(&request.project_id).await?;
        let created = until_cancelled(
            self.observe_async(
                crate::bench::record::PhaseKind::Allocate,
                self.backend.create(request, ledger),
            ),
            cancellation,
        )
        .await;
        let handle = match created {
            None => {
                // The create may have reached the provider. The in-flight marker
                // remains recorded, so a failed unknown-outcome write keeps the
                // journal for recovery and is reported as a warning.
                ledger.mark_outcome_unknown_tolerant();
                let outcome = self.cleanup(ledger, cancellation).await;
                return Err(finish_cancelled(
                    ledger,
                    CancelledContext {
                        primary: None,
                        warnings: Vec::new(),
                    },
                    cancellation,
                    outcome,
                ));
            }
            Some(Err(error)) => {
                let outcome = self.cleanup(ledger, cancellation).await;
                return Err(finish_failure(
                    ledger,
                    RunFailureInputs {
                        primary: RunError::Provision(error),
                        warnings: Vec::new(),
                    },
                    cancellation,
                    outcome,
                ));
            }
            Some(Ok(handle)) => handle,
        };
        self.report_created(&handle, request);
        Ok(handle)
    }

    /// Refuses before allocation when the configured SSH access route cannot
    /// be confirmed.
    ///
    /// In `project-key` mode the backend is asked for the project's enabled
    /// key state; `ephemeral` and `external` skip that query entirely. A
    /// confirmed empty listing or an unconfirmed state stops the run before
    /// `backend.create`, so no billable instance exists. Local prerequisites
    /// such as a readable identity file are checked by the CLI preparation
    /// before the orchestrator is constructed. The CLI runs the same check
    /// through [`crate::ssh_access::prepare_gated_run_request`] and marks the
    /// orchestrator with `with_ssh_access_checked`, so the provider is queried
    /// once per invocation.
    async fn check_ssh_access(&self, project_id: &str) -> Result<(), RunError<B::Error>> {
        if self.ssh_access_checked {
            return Ok(());
        }
        crate::ssh_access::check_project_keys(self.syncer.ssh_access(), || {
            self.backend.project_ssh_key_status(project_id)
        })
        .await
        .map_err(|refusal| RunError::SshAccess {
            error: crate::ssh_access::SshAccessError::Refused(refusal),
        })
    }

    /// Runs every phase with a scratch ledger, keeping the handle.
    ///
    /// The ledger is returned with the handle: the caller owns the teardown
    /// and must be able to clean up exactly what this run recorded.
    pub(super) async fn execute_phases_scratch(
        &self,
        request: &InstanceRequest,
        source: WorkspaceSource<'_>,
        remote_command: &str,
    ) -> Result<(InstanceHandle, ResourceLedger, ObservedRun), RunError<B::Error>> {
        let scratch = super::ScratchRun::new(request);
        let inputs = scratch.inputs(request, source, remote_command);
        let (handle, observed) = self.execute_phases_owned(inputs).await?;
        Ok((handle, scratch.ledger, observed))
    }

    /// Runs every phase with the caller's ledger, keeping the handle.
    async fn execute_phases_owned(
        &self,
        inputs: RunInputs<'_>,
    ) -> Result<(InstanceHandle, ObservedRun), RunError<B::Error>> {
        let RunInputs {
            request,
            ledger,
            source,
            remote_command,
            cancellation,
        } = inputs;
        let handle = self.create_instance(request, ledger, cancellation).await?;

        let report = Mutex::new(None);
        let work = async |instance: &InstanceHandle| {
            self.run_phases(RunWork {
                instance,
                request,
                source,
                remote_command,
                cancellation,
            })
            .await
        };
        let mut teardown =
            async |_instance, _cause| self.teardown_step(ledger, cancellation, &report).await;
        match provisioned::run_or_destroy(handle, work, &mut teardown).await {
            Ok((instance, observed)) => Ok((instance, observed)),
            Err(ProvisionedFailure::WorkFailed {
                error,
                teardown: teardown_result,
            }) => {
                let outcome = cleanup_outcome(teardown_result, take_report(&report));
                Err(compose_step_failure(StepFailureInputs {
                    ledger,
                    error,
                    warnings: Vec::new(),
                    cancellation,
                    outcome,
                }))
            }
            Err(ProvisionedFailure::TeardownFailed { completed, .. }) => match completed {},
        }
    }

    /// Waits for readiness and runs every later phase against the borrowed
    /// handle.
    ///
    /// Readiness is the first step here so a new phase cannot be added ahead of
    /// the gate that makes the connection usable.
    async fn run_phases(&self, work: RunWork<'_>) -> Result<ObservedRun, StepFailure<B::Error>> {
        let networking = until_cancelled(self.wait_for_ready(work.instance), work.cancellation)
            .await
            .transpose()
            .map_err(|error| StepFailure::Error(error).classify(work.cancellation))?
            .ok_or(StepFailure::Cancelled)?;
        let phase = RunPhase {
            networking: &networking,
            request: work.request,
            source: work.source,
            remote_command: work.remote_command,
        };
        self.prepare_and_run(&phase, work.cancellation)
            .await
            .map_err(|failure| failure.classify(work.cancellation))
    }

    /// Runs ownership-aware cleanup as one provisioned teardown step.
    ///
    /// A verified report is kept for the caller to fold into the outcome; a
    /// failure or interruption is reported to the scope so the outcome can be
    /// composed with its residue.
    pub(super) async fn teardown_step(
        &self,
        ledger: &ResourceLedger,
        cancellation: &Cancellation,
        report: &Mutex<Option<CleanupReport>>,
    ) -> Result<(), RunTeardownError> {
        match self.cleanup(ledger, cancellation).await {
            CleanupOutcome::Completed(value) => {
                *report.lock().unwrap_or_else(PoisonError::into_inner) = Some(value);
                Ok(())
            }
            CleanupOutcome::Failed(failure) => Err(RunTeardownError::Failed(failure)),
            CleanupOutcome::Interrupted => Err(RunTeardownError::Interrupted),
        }
    }

    /// Runs every phase between readiness and cleanup.
    ///
    /// Split from the top level so the sequence reads as one list of phases and
    /// each failure path is named in one place. No phase cleans up: the single
    /// top-level exit does, from the ledger.
    pub(super) async fn prepare_and_run(
        &self,
        phase: &RunPhase<'_>,
        cancellation: &Cancellation,
    ) -> Result<ObservedRun, StepFailure<B::Error>> {
        self.mount_volume_if_needed(phase.networking, phase.request)
            .map_err(StepFailure::Error)?;

        check_cancelled(cancellation)?;
        let dest = self.syncer.destination_for(phase.networking);
        self.sync_step(phase.source, &dest)?;

        if phase.request.cloud_init_user_data.is_some() {
            self.wait_for_cloud_init(phase.networking, cancellation)
                .await?;
        }

        check_cancelled(cancellation)?;
        let pre_stdout = self.run_hook(phase.networking, self.pre_workload_command.as_deref())?;
        check_cancelled(cancellation)?;
        let output = self.run_remote(phase.networking, phase.remote_command)?;
        // A signal that arrived while the blocking SSH call ran killed the
        // child; the command's own status is then meaningless, and the run is
        // reported as cancelled rather than as a remote failure.
        check_cancelled(cancellation)?;
        let post_stdout = self.run_hook(phase.networking, self.post_workload_command.as_deref())?;
        Ok(ObservedRun {
            output,
            pre_stdout,
            post_stdout,
        })
    }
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

/// The inputs one run's phases need after readiness is established.
///
/// Grouped so the phase sequence takes one argument rather than five, and so a
/// future phase cannot be added without deciding what it needs.
pub(super) struct RunPhase<'a> {
    /// How to reach it.
    pub(super) networking: &'a InstanceNetworking,
    /// The request that created it.
    pub(super) request: &'a InstanceRequest,
    /// The workspace to synchronize.
    pub(super) source: WorkspaceSource<'a>,
    /// The command to run.
    pub(super) remote_command: &'a str,
}

/// The helper and inputs the phase sequence needs.
struct RunWork<'a> {
    /// The instance the phases act on.
    instance: &'a InstanceHandle,
    /// The request that created it.
    request: &'a InstanceRequest,
    /// The workspace to synchronize.
    source: WorkspaceSource<'a>,
    /// The command to run.
    remote_command: &'a str,
    /// Cancellation view shared with the signal listener.
    cancellation: &'a Cancellation,
}
