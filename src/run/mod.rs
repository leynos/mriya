//! Orchestrates end-to-end remote runs over SSH.
//!
//! The run workflow provisions an instance via a backend, waits for TCP
//! reachability and then authenticated SSH readiness, synchronizes the local
//! workspace, executes a remote command using the system `ssh` client, and
//! cleans up. Every exit — success, remote failure, readiness failure,
//! provisioning failure, cancellation — passes through the same
//! ownership-aware cleanup, which works from the run's resource ledger rather
//! than from a single instance handle. Remote exit codes are preserved so
//! callers observe the same status locally.

use std::{fmt::Display, sync::Arc, time::Duration};

use camino::Utf8Path;
use mockable::{DefaultEnv, Env};
use shell_escape::unix::escape;

mod cancel_error;
mod cloud_init_wait;
mod error;
mod finish;
mod mount;
mod observation;
mod phases;
mod support;

pub use cancel_error::RunCancellation;
pub use error::{RunCleanupFailure, RunError, RunOutcome};
use finish::{RunCompletion, RunFailureInputs};
use support::{check_cancelled, remote_status_detail};

use crate::{
    backend::{Backend, InstanceHandle, InstanceNetworking, InstanceRequest},
    bench::observe::{NoopObserver, RunObserver},
    cancel::{Cancellation, until_cancelled},
    cleanup::{CleanupFailure, CleanupReport},
    ownership::ResourceLedger,
    provisioning::ProvisioningReporter,
    readiness::AccessReadiness,
    sync::{CommandRunner, RemoteCommandOutput, SyncError, Syncer},
    volume::VolumeBackend,
};

/// Delay between checks for the cloud-init completion marker.
const CLOUD_INIT_POLL_INTERVAL: Duration = Duration::from_secs(2);
/// Total time to wait for cloud-init to finish (ten minutes).
const CLOUD_INIT_WAIT_TIMEOUT: Duration = Duration::from_secs(600);
/// Longest the cache release may take before its SSH child is terminated.
const CACHE_RELEASE_TIMEOUT: Duration = Duration::from_secs(60);

/// Why the step sequence stopped short of a completed remote command.
pub(super) enum StepFailure<BackendError>
where
    BackendError: std::error::Error + 'static,
{
    /// A step failed; cleanup still runs.
    Error(RunError<BackendError>),
    /// A signal interrupted a step or arrived between steps.
    Cancelled,
}

/// How ownership-aware cleanup ended.
pub(super) enum CleanupOutcome {
    /// Cleanup verified every postcondition.
    Completed(CleanupReport),
    /// Cleanup ran but could not verify its postconditions.
    Failed(CleanupFailure),
    /// A second signal stopped cleanup before it finished.
    Interrupted,
}

/// Inputs shared by every step of one run.
#[derive(Clone, Copy)]
pub struct RunInputs<'a> {
    /// The request that describes the instance to provision.
    pub request: &'a InstanceRequest,
    /// The run's ownership ledger.
    pub ledger: &'a ResourceLedger,
    /// Local workspace to synchronize.
    pub source: &'a Utf8Path,
    /// Command to execute on the remote host.
    pub remote_command: &'a str,
    /// Cancellation view shared with the signal listener.
    pub cancellation: &'a Cancellation,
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

/// The result of a run that also ran the optional benchmark probes.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ObservedRun {
    /// The workload's own output, exactly as [`RunOrchestrator::execute`]
    /// returns it.
    pub output: RemoteCommandOutput,
    /// Standard output of the pre-workload hook, when one was configured.
    pub pre_stdout: Option<String>,
    /// Standard output of the post-workload hook, when one was configured.
    pub post_stdout: Option<String>,
}

/// Executes the remote run flow using the provided backend and syncer.
pub struct RunOrchestrator<B, R: CommandRunner> {
    /// Backend that creates, waits for, and cleans up the instance.
    backend: B,
    /// Syncer used for workspace transfer and remote command execution.
    syncer: Syncer<R>,
    /// Delay between cloud-init completion checks.
    cloud_init_poll_interval: Duration,
    /// Time allowed for cloud-init before a `ProvisioningTimeout` error.
    cloud_init_wait_timeout: Duration,
    /// Policy governing the authenticated SSH readiness gate.
    ///
    /// The defaults match the Scaleway backend's TCP readiness settings, so a
    /// run that used to become ready within its existing budget still does.
    access_readiness: AccessReadiness,
    /// Environment used for identity expansion.
    ///
    /// Production constructors install [`DefaultEnv`]; a caller can inject a
    /// fixed environment with [`Self::with_env`].
    env: Box<dyn Env>,
    /// Receives the phase timings of each run.
    ///
    /// Defaults to [`NoopObserver`], so a caller that does not ask for
    /// observation gets the same behaviour, the same return values, and the
    /// same phase order as before this field existed.
    observer: Box<dyn RunObserver>,
    /// Optional remote command run immediately before the workload.
    ///
    /// `None` on every ordinary run, which is why `mriya run` makes exactly the
    /// same remote calls it always did. A benchmark sets it to a probe command
    /// so the record can state what the guest actually provided.
    pre_workload_command: Option<String>,
    /// Optional remote command run immediately after the workload.
    post_workload_command: Option<String>,
    /// Receives the boot and cache allocation facts an operator should see.
    ///
    /// `None` by default, so an orchestrator built without a reporter keeps
    /// the same silent behaviour.
    reporter: Option<Arc<dyn ProvisioningReporter>>,
}

impl<B, R> std::fmt::Debug for RunOrchestrator<B, R>
where
    B: std::fmt::Debug,
    R: CommandRunner + std::fmt::Debug,
{
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("RunOrchestrator")
            .field("backend", &self.backend)
            .field("syncer", &self.syncer)
            .field("cloud_init_poll_interval", &self.cloud_init_poll_interval)
            .field("cloud_init_wait_timeout", &self.cloud_init_wait_timeout)
            .field("access_readiness", &self.access_readiness)
            .finish_non_exhaustive()
    }
}

impl<B, R> RunOrchestrator<B, R>
where
    B: Backend + VolumeBackend,
    B::Error: Display + Send + Sync + std::error::Error + 'static,
    R: CommandRunner,
{
    /// Creates a new orchestrator.
    #[must_use]
    pub fn new(backend: B, syncer: Syncer<R>) -> Self {
        Self {
            backend,
            syncer,
            cloud_init_poll_interval: CLOUD_INIT_POLL_INTERVAL,
            cloud_init_wait_timeout: CLOUD_INIT_WAIT_TIMEOUT,
            access_readiness: AccessReadiness::default(),
            env: Box::new(DefaultEnv),
            observer: Box::new(NoopObserver),
            pre_workload_command: None,
            post_workload_command: None,
            reporter: None,
        }
    }

    /// Sets a remote command to run immediately before the workload.
    ///
    /// The command's standard output is returned by
    /// [`RunOrchestrator::execute_observed`]. It is not part of the workload's
    /// own command, so a benchmark can probe the guest without changing the
    /// command it pins in the record.
    #[must_use]
    pub fn with_pre_workload_command(mut self, command: impl Into<String>) -> Self {
        self.pre_workload_command = Some(command.into());
        self
    }

    /// Sets a remote command to run immediately after the workload.
    #[must_use]
    pub fn with_post_workload_command(mut self, command: impl Into<String>) -> Self {
        self.post_workload_command = Some(command.into());
        self
    }

    /// Replaces the observer that receives this orchestrator's phase timings.
    ///
    /// The observer receives one start and one finish per phase, in the order
    /// the phases run. It cannot change what the run does: nothing the
    /// orchestrator does depends on anything it reports.
    ///
    /// # Examples
    ///
    /// ```ignore
    /// let observer = std::sync::Arc::new(RecordingObserver::default());
    /// let orchestrator = RunOrchestrator::new(backend, syncer)
    ///     .with_observer(Box::new(SharedObserver::new(observer.clone())));
    /// ```
    #[must_use]
    pub fn with_observer(mut self, observer: Box<dyn RunObserver>) -> Self {
        self.observer = observer;
        self
    }

    /// Returns the observer this orchestrator reports to.
    #[must_use]
    pub fn observer(&self) -> &dyn RunObserver { self.observer.as_ref() }

    /// Installs a reporter for the boot and cache allocation facts.
    ///
    /// For example, `with_reporter(Arc::new(StderrReporter::new(io::stderr())))`
    /// makes a run print one boot line and one cache line after the instance
    /// exists.
    #[must_use]
    pub fn with_reporter(mut self, reporter: Arc<dyn ProvisioningReporter>) -> Self {
        self.reporter = Some(reporter);
        self
    }

    /// Reports the created instance before any readiness check runs.
    ///
    /// The handle is billing from this point, and the cache setting comes from
    /// the request rather than the boot record.
    fn report_created(&self, handle: &InstanceHandle, request: &InstanceRequest) {
        if let Some(reporter) = self.reporter.as_deref() {
            reporter.instance_created(handle, request.volume_id.as_deref());
        }
    }

    /// Overrides the cloud-init polling interval.
    ///
    /// This is primarily used by tests to keep timeout scenarios fast.
    #[must_use]
    pub const fn with_cloud_init_poll_interval(mut self, interval: Duration) -> Self {
        self.cloud_init_poll_interval = interval;
        self
    }

    /// Overrides the cloud-init wait timeout.
    ///
    /// This is primarily used by tests to keep timeout scenarios fast.
    #[must_use]
    pub const fn with_cloud_init_wait_timeout(mut self, timeout: Duration) -> Self {
        self.cloud_init_wait_timeout = timeout;
        self
    }

    /// Overrides how long the workflow waits for authentication.
    ///
    /// The default budget is 300 seconds, matching the Scaleway backend's TCP
    /// readiness settings; the sync adapter supplies the probe interval. A
    /// shorter budget is primarily useful in tests that need the gate to give
    /// up quickly.
    #[must_use]
    pub const fn with_ssh_readiness_policy(mut self, readiness: AccessReadiness) -> Self {
        self.access_readiness = readiness;
        self
    }

    /// Injects the environment used for `~/` identity expansion.
    ///
    /// Production constructors use [`DefaultEnv`]; tests and embedding callers
    /// can install a fixed environment so no process-wide `HOME` is read.
    #[must_use]
    pub fn with_env(mut self, env: impl Env + 'static) -> Self {
        self.env = Box::new(env);
        self
    }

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

    /// Runs an optional hook command.
    ///
    /// A hook that is not configured is not run at all: there is no empty
    /// command and no extra round trip. A hook that exits non-zero has not done
    /// its job: its output may be a partial probe or no probe at all, and a
    /// benchmark must not record a measurement the hook did not make.
    fn run_hook(
        &self,
        networking: &InstanceNetworking,
        hook: Option<&str>,
    ) -> Result<Option<String>, StepFailure<B::Error>> {
        let Some(command) = hook else {
            return Ok(None);
        };
        match self
            .syncer
            .run_remote_raw_with_env(networking, command, self.env.as_ref())
        {
            Ok(output) if output.exit_code == Some(0) => Ok(Some(output.stdout)),
            Ok(output) => {
                let status = output
                    .exit_code
                    .map_or_else(|| String::from("unknown"), |code| code.to_string());
                let err = SyncError::CommandFailure {
                    program: self.syncer.config().ssh_bin.clone(),
                    status: output.exit_code,
                    status_text: status,
                    stderr: output.stderr,
                };
                Err(StepFailure::Error(RunError::Remote {
                    message: err.to_string(),
                    source: err,
                }))
            }
            Err(err) => Err(StepFailure::Error(RunError::Remote {
                message: err.to_string(),
                source: err,
            })),
        }
    }

    /// Releases the cache volume before cleanup so the guest stops writing.
    ///
    /// Failures are reported as warnings: the volume is detached by cleanup
    /// next, and a failed unmount must not stop that.
    fn release_cache(
        &self,
        request: &InstanceRequest,
        networking: Option<&InstanceNetworking>,
    ) -> Vec<String> {
        if request.volume_id.is_none() {
            return Vec::new();
        }
        let Some(ready) = networking else {
            return Vec::new();
        };

        let mount_path = &self.syncer.config().volume_mount_path;
        let escaped = escape(mount_path.as_str().into());
        let command = format!("sync; if mountpoint -q {escaped}; then sudo umount {escaped}; fi");
        // A stalled unmount must not stop cleanup: the volume is detached
        // next, and the warning already explains the failure.
        let deadline = std::time::Instant::now() + CACHE_RELEASE_TIMEOUT;
        match self.syncer.run_remote_raw_until(ready, &command, deadline) {
            Ok(output) if output.exit_code == Some(0) => Vec::new(),
            Ok(output) => vec![format!(
                "could not release the cache volume at {mount_path}: {detail}",
                detail = remote_status_detail(&output)
            )],
            Err(error) => vec![format!(
                "could not release the cache volume at {mount_path}: {error}"
            )],
        }
    }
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
