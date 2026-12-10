//! The run lifecycle: phases, cancellation checks, and outcome composition.
//!
//! Every exit — success, a failed step, and cancellation — runs the same
//! ownership-aware cleanup exactly once through the shared provisioned scope,
//! then composes one structured result. The scope borrows the instance for the
//! work and consumes it for teardown; the cleanup itself works from the run's
//! resource ledger, so it removes every owned resource rather than only the
//! instance handle.

use std::{
    convert::Infallible,
    fmt::Display,
    sync::{Mutex, PoisonError},
};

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
    finish::{RunCompletion, RunFailureInputs, finish_cancelled, finish_failure, finish_success},
    support::check_cancelled,
};
use crate::{
    backend::{Backend, InstanceHandle, InstanceNetworking, InstanceRequest},
    cancel::{Cancellation, until_cancelled},
    cleanup::{CleanupFailure, CleanupReport},
    ownership::{AllocationScope, ResourceLedger},
    provisioned::{self, ProvisionedFailure, TeardownCause},
    sync::{CommandRunner, RemoteCommandOutput},
    volume::VolumeBackend,
};

/// The instance the ownership-aware cleanup acts on.
///
/// The provisioned scope passes the handle to the teardown closure, but the
/// cleanup removes every resource the ledger recorded, so the handle is not
/// needed to identify it. Accepting it keeps the shared scope's contract.
type TeardownHandle = InstanceHandle;

/// Why one run's provisioned teardown did not verify.
///
/// The verified report is recorded separately for the successful case; this
/// type distinguishes the two ways teardown can fail so a work failure can
/// still be composed with the residue it produced.
#[derive(Debug)]
enum RunTeardownError {
    /// Ownership-aware cleanup could not verify its postconditions.
    Failed(CleanupFailure),
    /// A second signal stopped cleanup before it finished.
    Interrupted,
}

/// State shared between the work and teardown closures of one run.
///
/// The work closure records the networking details readiness reached; the
/// teardown closure uses them to release the cache volume before cleanup. The
/// notes that release produces are kept here until the outcome is composed.
#[derive(Debug, Default)]
struct RunScopeState {
    /// Networking details readiness reached, when it did.
    networking: Option<InstanceNetworking>,
    /// Notes gathered before cleanup, such as a failed cache release.
    warnings: Vec<String>,
}

/// Locks the scope state, treating a poisoned lock as recoverable.
///
/// The guarded value is plain data with no invariant a panic could break, so
/// carrying on after a panic keeps the teardown path running.
fn lock_state(state: &Mutex<RunScopeState>) -> std::sync::MutexGuard<'_, RunScopeState> {
    state.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Takes the verified cleanup report out of its holder.
fn take_report(report: &Mutex<Option<CleanupReport>>) -> Option<CleanupReport> {
    report.lock().unwrap_or_else(PoisonError::into_inner).take()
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
    warnings: Vec<String>,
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
    match error {
        StepFailure::Cancelled => finish_cancelled(ledger, warnings, cancellation, outcome),
        StepFailure::Error(primary) => finish_failure(
            ledger,
            RunFailureInputs { primary, warnings },
            cancellation,
            outcome,
        ),
    }
}

/// Converts the scope's teardown result into the cleanup outcome to compose.
fn cleanup_outcome(
    teardown: Option<RunTeardownError>,
    report: Option<CleanupReport>,
) -> CleanupOutcome {
    match teardown {
        Some(RunTeardownError::Failed(failure)) => CleanupOutcome::Failed(failure),
        Some(RunTeardownError::Interrupted) => CleanupOutcome::Interrupted,
        None => CleanupOutcome::Completed(report.unwrap_or_default()),
    }
}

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
        let ledger = crate::ownership::ResourceLedger::in_memory(AllocationScope::new(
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
    /// [`RunOrchestrator::execute`] does; a caller that receives the handle and
    /// ledger owns the teardown and calls
    /// [`RunOrchestrator::teardown_observed`].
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
    ) -> Result<(InstanceHandle, ResourceLedger, ObservedRun), RunError<B::Error>> {
        let ledger = crate::ownership::ResourceLedger::in_memory(AllocationScope::new(
            request.zone.clone(),
            request.project_id.clone(),
        ));
        let cancellation = Cancellation::never();
        let (handle, observed) = self
            .execute_phases_owned(RunInputs {
                request,
                ledger: &ledger,
                source,
                remote_command,
                cancellation: &cancellation,
            })
            .await?;
        Ok((handle, ledger, observed))
    }

    /// Tears down an allocation whose phases completed.
    ///
    /// The teardown runs through the shared provisioned scope, so the
    /// ownership-aware cleanup runs exactly once. The handle is consumed by the
    /// scope; the cleanup itself works from the ledger.
    ///
    /// # Errors
    ///
    /// Returns [`RunError`] when cleanup cannot verify its postconditions.
    pub async fn teardown_observed(
        &self,
        handle: InstanceHandle,
        ledger: &ResourceLedger,
    ) -> Result<(), RunError<B::Error>> {
        let cancellation = Cancellation::never();
        let report = Mutex::new(None);
        let mut teardown =
            async |_instance, _cause| self.teardown_step(ledger, &cancellation, &report).await;
        provisioned::release(handle, &mut teardown)
            .await
            .map_err(|failure| {
                failure.into_error(
                    |_teardown, impossible: Infallible| match impossible {},
                    |(), error| compose_teardown_failure(ledger, error, None, Vec::new()),
                )
            })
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
            let networking =
                match until_cancelled(self.wait_for_ready(instance), cancellation).await {
                    None => return Err(StepFailure::Cancelled),
                    Some(Err(error)) => return Err(StepFailure::Error(error)),
                    Some(Ok(networking)) => networking,
                };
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
            let networking = lock_state(&state).networking.clone();
            let mut warnings = self.release_cache(request, networking.as_ref());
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

    /// Creates the instance and reports it, cleaning up when creation fails.
    ///
    /// The create may have succeeded after a cancelled future was dropped, so
    /// a cancellation marks the outcome unknown before cleanup. A failed create
    /// still runs ownership-aware cleanup because the backend records every
    /// resource the provider confirmed, including on its error path.
    async fn create_instance(
        &self,
        request: &InstanceRequest,
        ledger: &ResourceLedger,
        cancellation: &Cancellation,
    ) -> Result<InstanceHandle, RunError<B::Error>> {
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
                ledger.mark_outcome_unknown();
                let outcome = self.cleanup(ledger, cancellation).await;
                return Err(finish_cancelled(ledger, Vec::new(), cancellation, outcome));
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

    /// Runs every phase with an in-memory ledger, keeping the handle.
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
                Err(match error {
                    StepFailure::Cancelled => {
                        finish_cancelled(ledger, Vec::new(), cancellation, outcome)
                    }
                    StepFailure::Error(primary) => finish_failure(
                        ledger,
                        RunFailureInputs {
                            primary,
                            warnings: Vec::new(),
                        },
                        cancellation,
                        outcome,
                    ),
                })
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
        let networking =
            match until_cancelled(self.wait_for_ready(work.instance), work.cancellation).await {
                None => return Err(StepFailure::Cancelled),
                Some(Err(error)) => return Err(StepFailure::Error(error)),
                Some(Ok(networking)) => networking,
            };
        let phase = RunPhase {
            networking: &networking,
            request: work.request,
            source: work.source,
            remote_command: work.remote_command,
        };
        self.prepare_and_run(&phase, work.cancellation).await
    }

    /// Runs ownership-aware cleanup as one provisioned teardown step.
    ///
    /// A verified report is kept for the caller to fold into the outcome; a
    /// failure or interruption is reported to the scope so the outcome can be
    /// composed with its residue.
    async fn teardown_step(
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

/// Composes a teardown failure after the workload completed.
///
/// A cleanup failure is reported as [`RunError::Teardown`] carrying the
/// completed run, so the remote status stays visible. An interrupted cleanup
/// keeps the completed output in the structured cleanup failure.
fn compose_teardown_failure<BackendError>(
    ledger: &ResourceLedger,
    error: RunTeardownError,
    completed: Option<ObservedRun>,
    warnings: Vec<String>,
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
                journal: ledger.journal_path(),
                interrupted: true,
                signal: None,
                warnings,
            }),
        },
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

/// The helper and inputs the phase sequence needs.
struct RunWork<'a> {
    /// The instance the phases act on.
    instance: &'a InstanceHandle,
    /// The request that created it.
    request: &'a InstanceRequest,
    /// The workspace to synchronize.
    source: &'a Utf8Path,
    /// The command to run.
    remote_command: &'a str,
    /// Cancellation view shared with the signal listener.
    cancellation: &'a Cancellation,
}
