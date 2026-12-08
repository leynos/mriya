//! The run lifecycle: phases, cancellation checks, and outcome composition.
//!
//! Every exit — success, a failed step, and cancellation — runs the same
//! ownership-aware cleanup and composes one structured result.

use std::fmt::Display;

use camino::Utf8Path;

use super::{
    CleanupOutcome,
    ObservedRun,
    RunCleanupFailure,
    RunError,
    RunInputs,
    RunOrchestrator,
    RunOutcome,
    StepFailure,
    finish::{RunCompletion, RunFailureInputs},
    support::check_cancelled,
};
use crate::{
    backend::{Backend, InstanceNetworking, InstanceRequest},
    cancel::{Cancellation, until_cancelled},
    ownership::ResourceLedger,
    sync::{CommandRunner, RemoteCommandOutput},
    volume::VolumeBackend,
};

impl<B, R> RunOrchestrator<B, R>
where
    B: Backend + VolumeBackend,
    B::Error: Display + Send + Sync + std::error::Error + 'static,
    R: CommandRunner,
{
    /// Runs the end-to-end workflow and returns the remote command output.
    ///
    /// The remote exit code is returned even when non-zero. Ownership-aware
    /// cleanup is always attempted; when cleanup fails the error is surfaced
    /// even if the remote command succeeded.
    ///
    /// This entry point exists for callers that hold no durable ledger, such as
    /// the benchmark harness and in-process tests: it creates an in-memory
    /// ledger for the run. The binary uses [`RunOrchestrator::execute_owned`],
    /// which takes the journal-backed ledger that `mriya recover` replays.
    ///
    /// # Errors
    ///
    /// Returns [`RunError`] when provisioning, readiness checks,
    /// synchronization, remote execution, cleanup, or cancellation fail.
    pub async fn execute(
        &self,
        request: &InstanceRequest,
        source: &Utf8Path,
        remote_command: &str,
    ) -> Result<RemoteCommandOutput, RunError<B::Error>> {
        self.execute_observed(request, source, remote_command)
            .await
            .map(|observed| observed.output)
    }

    /// Runs the workflow and returns the workload output with the two optional
    /// probe outputs.
    ///
    /// With neither hook configured this performs exactly the calls
    /// [`RunOrchestrator::execute`] performs and makes no extra remote calls,
    /// so an ordinary run is unchanged. A benchmark sets both hooks and reads
    /// the guest facts they report.
    ///
    /// # Errors
    ///
    /// Returns [`RunError`] for the same reasons [`RunOrchestrator::execute`]
    /// does. A hook that fails is reported as a remote failure, because a
    /// benchmark that could not measure the guest has not measured the run.
    pub async fn execute_observed(
        &self,
        request: &InstanceRequest,
        source: &Utf8Path,
        remote_command: &str,
    ) -> Result<ObservedRun, RunError<B::Error>> {
        let ledger =
            crate::ownership::ResourceLedger::in_memory(crate::ownership::AllocationScope::new(
                request.zone.clone(),
                request.project_id.clone(),
            ));
        let cancellation = Cancellation::never();
        let (observed, _warnings) = self
            .execute_owned_observed(RunInputs {
                request,
                ledger: &ledger,
                source,
                remote_command,
                cancellation: &cancellation,
            })
            .await?;
        Ok(observed)
    }

    /// Runs every phase up to the post-workload probe and returns the
    /// ownership ledger alongside the result.
    ///
    /// The instance is not destroyed, so a caller with two separate deadlines
    /// can bound the work and the teardown independently. Any failure before
    /// the return cleans up through the ledger, exactly as
    /// [`RunOrchestrator::execute`] does; a caller that receives the ledger owns
    /// the teardown and calls [`RunOrchestrator::teardown_observed`].
    ///
    /// # Errors
    ///
    /// Returns [`RunError`] for the same reasons [`RunOrchestrator::execute`]
    /// does.
    pub async fn execute_phases(
        &self,
        request: &InstanceRequest,
        source: &Utf8Path,
        remote_command: &str,
    ) -> Result<(ResourceLedger, ObservedRun), RunError<B::Error>> {
        let ledger =
            crate::ownership::ResourceLedger::in_memory(crate::ownership::AllocationScope::new(
                request.zone.clone(),
                request.project_id.clone(),
            ));
        let cancellation = Cancellation::never();
        let inputs = RunInputs {
            request,
            ledger: &ledger,
            source,
            remote_command,
            cancellation: &cancellation,
        };
        let (outcome, _networking) = self.run_steps(inputs).await;
        match outcome {
            StepOutcome::Completed(observed) => Ok((ledger, observed)),
            StepOutcome::Cancelled => Err(self
                .finish_cancelled(&ledger, Vec::new(), &cancellation)
                .await),
            StepOutcome::Failed(error) => Err(self
                .finish_failure(
                    &ledger,
                    RunFailureInputs {
                        primary: error,
                        warnings: Vec::new(),
                    },
                    &cancellation,
                )
                .await),
        }
    }

    /// Tears down an allocation whose phases completed.
    ///
    /// # Errors
    ///
    /// Returns [`RunError`] when cleanup cannot verify its postconditions.
    pub async fn teardown_observed(
        &self,
        ledger: &ResourceLedger,
    ) -> Result<(), RunError<B::Error>> {
        let cancellation = Cancellation::never();
        match self.cleanup(ledger, &cancellation).await {
            CleanupOutcome::Completed(_) => Ok(()),
            CleanupOutcome::Failed(failure) => Err(RunError::Cleanup {
                failure: Box::new(RunCleanupFailure {
                    primary: None,
                    output: None,
                    cleanup: Some(failure),
                    cleanup_verified: false,
                    journal: ledger.journal_path(),
                    interrupted: false,
                    signal: None,
                    warnings: Vec::new(),
                }),
            }),
            // A cancellation that never fires cannot interrupt cleanup, but
            // the arm is handled rather than asserted: a stray interruption
            // must still be reported as an unverified cleanup.
            CleanupOutcome::Interrupted => Err(RunError::Cleanup {
                failure: Box::new(RunCleanupFailure {
                    primary: None,
                    output: None,
                    cleanup: None,
                    cleanup_verified: false,
                    journal: ledger.journal_path(),
                    interrupted: true,
                    signal: None,
                    warnings: Vec::new(),
                }),
            }),
        }
    }

    /// Runs the workflow with the caller's ledger and cancellation view.
    ///
    /// Every exit — success, step failure, or cancellation — runs
    /// ownership-aware cleanup and composes one structured result. A non-zero
    /// remote status is part of the output, not an error.
    ///
    /// # Parameters
    ///
    /// - `inputs`: the request, ledger, source tree, remote command, and cancellation view for this
    ///   run.
    ///
    /// # Returns
    ///
    /// A [`RunOutcome`] carrying the remote output and any non-fatal notes.
    ///
    /// # Errors
    ///
    /// Returns [`RunError`] when provisioning, readiness checks,
    /// synchronization, remote execution, cleanup, or cancellation must be
    /// reported. A non-zero remote status is never a [`RunError`].
    pub async fn execute_owned(
        &self,
        inputs: RunInputs<'_>,
    ) -> Result<RunOutcome, RunError<B::Error>> {
        let (observed, warnings) = self.execute_owned_observed(inputs).await?;
        Ok(RunOutcome {
            output: observed.output,
            warnings,
        })
    }

    /// Runs the workflow and returns the observed run plus its notes.
    async fn execute_owned_observed(
        &self,
        inputs: RunInputs<'_>,
    ) -> Result<(ObservedRun, Vec<String>), RunError<B::Error>> {
        let (outcome, networking) = self.run_steps(inputs).await;
        let warnings = self.release_cache(inputs.request, networking.as_ref());
        match outcome {
            StepOutcome::Completed(observed) => {
                let finished = self
                    .finish_success(
                        inputs.ledger,
                        RunCompletion {
                            output: observed.output.clone(),
                            warnings,
                        },
                        inputs.cancellation,
                    )
                    .await?;
                Ok((
                    ObservedRun {
                        output: finished.output,
                        ..observed
                    },
                    finished.warnings,
                ))
            }
            StepOutcome::Failed(error) => Err(self
                .finish_failure(
                    inputs.ledger,
                    RunFailureInputs {
                        primary: error,
                        warnings,
                    },
                    inputs.cancellation,
                )
                .await),
            StepOutcome::Cancelled => Err(self
                .finish_cancelled(inputs.ledger, warnings, inputs.cancellation)
                .await),
        }
    }

    /// Runs the provisioning, readiness, sync, cloud-init, and remote steps.
    ///
    /// Returns the outcome and, whenever readiness was reached, the networking
    /// details the cache release needs.
    async fn run_steps(
        &self,
        inputs: RunInputs<'_>,
    ) -> (StepOutcome<B::Error>, Option<InstanceNetworking>) {
        let RunInputs {
            request,
            ledger,
            source,
            remote_command,
            cancellation,
        } = inputs;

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
                // The create may have succeeded after the future was dropped;
                // the flag keeps the journal so recovery reconciles the tag.
                ledger.mark_outcome_unknown();
                return (StepOutcome::Cancelled, None);
            }
            Some(Err(error)) => {
                return (StepOutcome::Failed(RunError::Provision(error)), None);
            }
            Some(Ok(handle)) => handle,
        };
        self.report_created(&handle, request);

        let readiness = self.wait_for_ready(&handle);
        let networking = match until_cancelled(readiness, cancellation).await {
            None => return (StepOutcome::Cancelled, None),
            Some(Err(error)) => return (StepOutcome::Failed(error), None),
            Some(Ok(networking)) => networking,
        };

        let phase = RunPhase {
            networking: &networking,
            request,
            source,
            remote_command,
        };
        let outcome = match self.prepare_and_run(&phase, cancellation).await {
            Ok(observed) => StepOutcome::Completed(observed),
            Err(StepFailure::Cancelled) => StepOutcome::Cancelled,
            Err(StepFailure::Error(error)) => StepOutcome::Failed(error),
        };
        (outcome, Some(networking))
    }

    /// Runs every phase between readiness and cleanup.
    ///
    /// Split from the top level so the sequence reads as one list of phases and
    /// each failure path is named in one place. No phase cleans up: the single
    /// top-level exit does, from the ledger.
    async fn prepare_and_run(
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

/// The inputs one run's phases need after readiness is established.
///
/// Grouped so the phase sequence takes one argument rather than five, and so a
/// future phase cannot be added without deciding what it needs.
struct RunPhase<'a> {
    /// How to reach it.
    networking: &'a InstanceNetworking,
    /// The request that created it.
    request: &'a InstanceRequest,
    /// The workspace to synchronize.
    source: &'a Utf8Path,
    /// The command to run.
    remote_command: &'a str,
}

/// Outcome of the step sequence, keeping the observed hooks on success.
enum StepOutcome<BackendError>
where
    BackendError: std::error::Error + 'static,
{
    /// Every step completed.
    Completed(ObservedRun),
    /// A step failed.
    Failed(RunError<BackendError>),
    /// A signal interrupted the sequence.
    Cancelled,
}
