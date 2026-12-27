//! The run lifecycle: phases, cancellation checks, and outcome composition.
//!
//! Every exit runs the same ownership-aware cleanup once through the shared
//! provisioned scope; cleanup works from the resource ledger, so it removes
//! every owned resource rather than only the instance handle.

use std::{
    convert::Infallible,
    fmt::Display,
    sync::{Mutex, PoisonError},
};

mod controlled;
mod outcome;
mod scratch;
mod steps;

use scratch::ScratchRun;
use steps::{RunPhase, StepFailureInputs, compose_step_failure, compose_teardown_failure};

use super::{
    CleanupOutcome,
    ObservedRun,
    RunError,
    RunInputs,
    RunOrchestrator,
    RunOutcome,
    RunWarning,
    StepFailure,
    finish::{RunCompletion, finish_success},
};
use crate::{
    backend::{Backend, InstanceHandle, InstanceNetworking, InstanceRequest},
    cancel::{Cancellation, until_cancelled},
    cleanup::{CleanupFailure, CleanupReport},
    ownership::ResourceLedger,
    provisioned::{self, ProvisionedFailure, TeardownCause},
    sync::{CommandRunner, RemoteCommandOutput, WorkspaceSource},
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
    warnings: Vec<super::error::RunWarning>,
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
    warnings: Vec<super::error::RunWarning>,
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
    /// # Parameters
    ///
    /// - `request`: the instance to provision and its attached resources.
    /// - `source`: the local workspace to synchronize.
    /// - `remote_command`: the command to execute on the remote host.
    ///
    /// # Returns
    ///
    /// The workload's captured output, including a non-zero remote exit status.
    ///
    /// # Errors
    ///
    /// Returns [`RunError`] when provisioning, readiness checks,
    /// synchronization, remote execution, cleanup, or cancellation fail.
    pub async fn execute<'a>(
        &self,
        request: &InstanceRequest,
        source: impl Into<WorkspaceSource<'a>>,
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
    /// # Parameters
    ///
    /// - `request`: the instance to provision and its attached resources.
    /// - `source`: the local workspace to synchronize.
    /// - `remote_command`: the workload to execute on the remote host.
    ///
    /// # Returns
    ///
    /// The workload output plus the standard output of either probe hook,
    /// absent when that hook is not configured.
    ///
    /// # Errors
    ///
    /// Returns [`RunError`] for the same reasons [`RunOrchestrator::execute`]
    /// does. A hook that fails is reported as a remote failure, because a
    /// benchmark that could not measure the guest has not measured the run.
    pub async fn execute_observed<'a>(
        &self,
        request: &InstanceRequest,
        source: impl Into<WorkspaceSource<'a>>,
        remote_command: &str,
    ) -> Result<ObservedRun, RunError<B::Error>> {
        let scratch = ScratchRun::new(request);
        let inputs = scratch.inputs(request, source.into(), remote_command);
        let (observed, _warnings) = self.execute_owned_observed(inputs).await?;
        Ok(observed)
    }

    /// Runs every phase up to the post-workload probe and returns the
    /// ownership ledger alongside the result.
    ///
    /// The instance is not destroyed, so a caller with two separate deadlines
    /// can bound the work and the teardown independently. Any failure before
    /// the return cleans up through the ledger, exactly as
    /// [`RunOrchestrator::execute`] does. Ownership of teardown passes to the
    /// caller on success: nothing this method returns is cleaned up on the
    /// caller's behalf, and the caller must pass the returned handle and ledger
    /// to [`RunOrchestrator::teardown_observed`].
    ///
    /// # Parameters
    ///
    /// - `request`: the instance to provision and its attached resources.
    /// - `source`: the local workspace to synchronize.
    /// - `remote_command`: the workload to execute on the remote host.
    ///
    /// # Returns
    ///
    /// The live instance handle, the ledger that recorded its resources, and
    /// the observed workload. Both the handle and the ledger belong to the
    /// caller for teardown.
    ///
    /// # Errors
    ///
    /// Returns [`RunError`] for the same reasons [`RunOrchestrator::execute`]
    /// does. A failure cleans up through the ledger before returning.
    pub async fn execute_phases<'a>(
        &self,
        request: &InstanceRequest,
        source: impl Into<WorkspaceSource<'a>>,
        remote_command: &str,
    ) -> Result<(InstanceHandle, ResourceLedger, ObservedRun), RunError<B::Error>> {
        self.execute_phases_scratch(request, source.into(), remote_command)
            .await
    }

    /// Tears down an allocation whose phases completed.
    ///
    /// The teardown runs through the shared provisioned scope, so the
    /// ownership-aware cleanup runs exactly once. The handle is consumed by the
    /// scope; the cleanup itself works from the ledger.
    ///
    /// # Parameters
    ///
    /// - `handle`: the live instance returned by [`RunOrchestrator::execute_phases`].
    /// - `ledger`: the ledger returned with that same handle. It must be the one that recorded this
    ///   allocation, because cleanup removes exactly the resources recorded there; a different or
    ///   empty ledger cannot prove what may be deleted.
    ///
    /// # Returns
    ///
    /// `Ok(())` once cleanup has verified every postcondition.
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
    ) -> Result<(ObservedRun, Vec<RunWarning>), RunError<B::Error>> {
        if let Some(control) = self.control.clone() {
            return self.execute_controlled_observed(inputs, &control).await;
        }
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
