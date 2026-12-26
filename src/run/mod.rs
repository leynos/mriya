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

use mockable::{DefaultEnv, Env};

mod cancel_error;
mod cloud_init_wait;
mod error;
mod finish;
mod flow;
mod mount;
mod observation;
mod phases;
mod support;

pub use cancel_error::RunCancellation;
pub use error::{RunCleanupFailure, RunError, RunOutcome, RunWarning};

use crate::{
    backend::{Backend, InstanceHandle, InstanceNetworking, InstanceRequest},
    bench::observe::{NoopObserver, RunObserver},
    cancel::Cancellation,
    cleanup::{CleanupFailure, CleanupReport},
    ownership::ResourceLedger,
    provisioning::ProvisioningReporter,
    readiness::AccessReadiness,
    sync::{CommandRunner, RemoteCommandOutput, SyncError, Syncer, WorkspaceSource},
    volume::VolumeBackend,
};

/// Delay between checks for the cloud-init completion marker.
const CLOUD_INIT_POLL_INTERVAL: Duration = Duration::from_secs(2);
/// Total time to wait for cloud-init to finish (ten minutes).
const CLOUD_INIT_WAIT_TIMEOUT: Duration = Duration::from_secs(600);

/// Why the step sequence stopped short of a completed remote command.
pub(super) enum StepFailure<BackendError>
where
    BackendError: std::error::Error + 'static,
{
    /// A step failed before any signal arrived; cleanup still runs.
    Error(RunError<BackendError>),
    /// A signal interrupted a step or arrived between steps.
    Cancelled,
    /// A step failed while cancellation was already active.
    ///
    /// Classified when the step fails, before teardown starts, so a signal
    /// that arrives only during cleanup cannot reclassify an earlier failure
    /// as a cancellation.
    CancelledWithPrimary(RunError<BackendError>),
}

impl<BackendError> StepFailure<BackendError>
where
    BackendError: std::error::Error + 'static,
{
    /// Records whether cancellation was active when this failure occurred.
    ///
    /// Call this before teardown starts: a signal arriving during cleanup
    /// must not change how a failure from the finished step is reported.
    pub(super) fn classify(self, cancellation: &Cancellation) -> Self {
        match self {
            Self::Error(error) if cancellation.is_cancelled() => Self::CancelledWithPrimary(error),
            other => other,
        }
    }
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
    /// Domain-neutral reference to the workspace to synchronize.
    pub source: WorkspaceSource<'a>,
    /// Command to execute on the remote host.
    pub remote_command: &'a str,
    /// Cancellation view shared with the signal listener.
    pub cancellation: &'a Cancellation,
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
    /// Whether the caller already ran the pre-allocation SSH access gate.
    ///
    /// `mriya run` confirms the gate through
    /// [`crate::ssh_access::prepare_gated_run_request`] before building the
    /// orchestrator and sets this to avoid a second provider query. Direct
    /// callers leave it false and keep the gate before allocation.
    ssh_access_checked: bool,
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
            ssh_access_checked: false,
        }
    }

    /// Records that the pre-allocation SSH access gate already ran.
    ///
    /// `mriya run` calls
    /// [`crate::ssh_access::prepare_gated_run_request`], which checks the
    /// identity file and queries the project key status once, then builds the
    /// orchestrator with this flag so the query is not repeated. Direct
    /// callers leave the default and keep the gate before allocation.
    #[must_use]
    pub const fn with_ssh_access_checked(mut self) -> Self {
        self.ssh_access_checked = true;
        self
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
    /// next, and a failed unmount must not stop that. The release call uses
    /// this orchestrator's injected environment, so a `~/` SSH identity is
    /// expanded exactly as it is for the mount and the workload; reading the
    /// process `HOME` here would let the two disagree.
    fn release_cache(
        &self,
        request: &InstanceRequest,
        networking: Option<&InstanceNetworking>,
    ) -> Vec<RunWarning> {
        if request.volume_id.is_none() {
            return Vec::new();
        }
        let Some(ready) = networking else {
            return Vec::new();
        };

        let mount_path = &self.syncer.config().volume_mount_path;
        match self.syncer.release_cache(ready, self.env.as_ref()) {
            Ok(()) => Vec::new(),
            Err(error) => vec![RunWarning::CacheRelease {
                mount_path: mount_path.clone(),
                detail: error.to_string(),
            }],
        }
    }
}
