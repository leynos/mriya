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
mod hooks;
mod mount;
mod observation;
mod phases;
mod support;

pub use cancel_error::RunCancellation;
pub use error::{RunCleanupFailure, RunError, RunOutcome, RunWarning};

use crate::{
    backend::{Backend, InstanceHandle, InstanceNetworking, InstanceRequest},
    bench::observe::{NoopObserver, RunObserver},
    provisioning::ProvisioningReporter,
    readiness::AccessReadiness,
    sync::{CommandRunner, ControlledCall, RemoteCommandOutput, SyncError, Syncer},
    volume::VolumeBackend,
};

/// Delay between checks for the cloud-init completion marker.
const CLOUD_INIT_POLL_INTERVAL: Duration = Duration::from_secs(2);
/// Total time to wait for cloud-init to finish (ten minutes).
const CLOUD_INIT_WAIT_TIMEOUT: Duration = Duration::from_secs(600);

mod types;
pub(super) use types::{CleanupOutcome, HookContext, StepFailure};
pub use types::{ObservedRun, RunInputs};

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
    /// Optional shared run control for cancellation, stop status, and budget.
    ///
    /// `None` by default so `init` and the benchmark's split lifecycle keep
    /// their existing contracts. `mriya run` installs a control before its
    /// first allocation request.
    control: Option<crate::run_control::RunControl>,
    /// Optional budget for teardown itself, measured from the start of
    /// teardown. `mriya run` gives teardown its own 120-second budget.
    teardown_budget: Option<Duration>,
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
            .field("control", &self.control)
            .field("teardown_budget", &self.teardown_budget)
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
            control: None,
            teardown_budget: None,
        }
    }

    /// Installs the shared run control used for cancellation and status.
    ///
    /// With a control installed, phase boundaries stop admitting work after a
    /// signal or deadline, runner calls use the controlled process-group path,
    /// and a stop is reported as [`RunError::Stopped`].
    ///
    /// # Parameters
    ///
    /// - `control`: shared control carrying the deadline, stop signal, and resource inventory for
    ///   this run.
    ///
    /// # Returns
    ///
    /// This orchestrator with the run control installed.
    #[must_use]
    pub fn with_run_control(mut self, control: crate::run_control::RunControl) -> Self {
        self.control = Some(control);
        self
    }

    /// Returns the installed run control, when there is one.
    ///
    /// # Returns
    ///
    /// A reference to the installed run control, or `None` when the run is not
    /// controlled.
    #[must_use]
    pub const fn run_control(&self) -> Option<&crate::run_control::RunControl> {
        self.control.as_ref()
    }

    /// Sets a separate budget for teardown, measured from when teardown starts.
    ///
    /// The budget bounds cleanup only: the run's work budget keeps its own
    /// deadline and does not consume teardown time. It applies only to
    /// controlled execution, which calls `Backend::cleanup_until` with the
    /// deadline derived from this budget; the non-controlled `execute` path
    /// ignores it. `mriya run` installs the 120-second teardown budget; `init`
    /// and benchmarks leave it unset.
    ///
    /// # Parameters
    ///
    /// - `budget`: maximum time teardown may take from when it starts.
    ///
    /// # Returns
    ///
    /// This orchestrator with the teardown budget installed.
    #[must_use]
    pub const fn with_teardown_budget(mut self, budget: Duration) -> Self {
        self.teardown_budget = Some(budget);
        self
    }

    /// Returns the configured teardown budget, when one is installed.
    ///
    /// # Returns
    ///
    /// The configured teardown duration, or `None` when teardown shares the
    /// provider's default wait window.
    #[must_use]
    pub const fn teardown_budget(&self) -> Option<Duration> { self.teardown_budget }

    /// Maps a sync-layer failure to the run error vocabulary, classifying a
    /// stop before interpreting remote output.
    pub(super) fn classify_sync_error(
        &self,
        failure: SyncError,
        context: HookContext,
    ) -> RunError<B::Error> {
        if let SyncError::Cancelled { reason, .. } = &failure {
            return RunError::Stopped {
                reason: *reason,
                message: failure.to_string(),
            };
        }
        if let Some(reason) = self
            .control
            .as_ref()
            .and_then(crate::run_control::RunControl::poll_stop)
        {
            return RunError::Stopped {
                reason,
                message: failure.to_string(),
            };
        }
        match context {
            HookContext::Sync => RunError::Sync {
                message: failure.to_string(),
                source: failure,
            },
            HookContext::Provisioning => RunError::Provisioning {
                message: failure.to_string(),
                source: failure,
            },
            HookContext::Remote => match failure {
                SyncError::Transport { .. } => RunError::Transport {
                    message: failure.to_string(),
                    source: failure,
                },
                other => RunError::Remote {
                    message: other.to_string(),
                    source: other,
                },
            },
        }
    }

    /// Runs a raw hook or cloud-init check under the installed control when
    /// present.
    pub(super) fn run_hook_raw(
        &self,
        networking: &InstanceNetworking,
        command: &str,
    ) -> Result<RemoteCommandOutput, SyncError> {
        self.control.as_ref().map_or_else(
            || {
                self.syncer
                    .run_remote_raw_with_env(networking, command, self.env.as_ref())
            },
            |control| {
                self.syncer.run_remote_raw_controlled(
                    networking,
                    command,
                    &ControlledCall::new(control, self.env.as_ref()),
                )
            },
        )
    }

    /// Builds the remote failure for a hook command that exited non-zero.
    pub(super) fn hook_failure(&self, output: RemoteCommandOutput) -> RunError<B::Error> {
        let status = output
            .exit_code
            .map_or_else(|| String::from("unknown"), |code| code.to_string());
        let failure = SyncError::CommandFailure {
            program: self.syncer.config().ssh_bin.clone(),
            status: output.exit_code,
            status_text: status,
            stderr: output.stderr,
        };
        RunError::Remote {
            message: failure.to_string(),
            source: failure,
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
}
