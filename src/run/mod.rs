//! Orchestrates end-to-end remote runs over SSH.
//!
//! The run workflow provisions an instance via a backend, waits for TCP
//! reachability and then authenticated SSH readiness, synchronizes the local
//! workspace, executes a remote command using the system `ssh` client, and
//! tears the instance down. Remote exit codes are preserved so callers observe
//! the same status locally.

use std::{convert::Infallible, fmt::Display, sync::Arc, time::Duration};

use camino::Utf8Path;
use mockable::{DefaultEnv, Env};

mod error;
mod lifecycle;
mod mount;
mod observation;
mod observed;
mod phases;

pub use error::RunError;
use observed::HookCapture;
pub use observed::ObservedRun;

use crate::{
    backend::{Backend, InstanceHandle, InstanceNetworking, InstanceRequest},
    bench::observe::{NoopObserver, RunObserver},
    provisioned,
    provisioning::ProvisioningReporter,
    readiness::AccessReadiness,
    sync::{CommandRunner, RemoteCommandOutput, SyncError, Syncer},
    volume::VolumeBackend,
};

/// Delay between checks for the cloud-init completion marker.
const CLOUD_INIT_POLL_INTERVAL: Duration = Duration::from_secs(2);
/// Total time to wait for cloud-init to finish (ten minutes).
const CLOUD_INIT_WAIT_TIMEOUT: Duration = Duration::from_secs(600);

/// The inputs one run's phases need after readiness is established.
///
/// Grouped so the phase sequence takes one argument rather than five, and so a
/// future phase cannot be added without deciding what it needs. The handle is
/// deliberately absent: after readiness, the phases act on the connection, and
/// teardown is the provisioned scope's job rather than a phase's.
struct RunPhase<'a> {
    /// How to reach the instance.
    networking: &'a InstanceNetworking,
    /// The request that created it.
    request: &'a InstanceRequest,
    /// The workspace to synchronize.
    source: &'a Utf8Path,
    /// The command to run.
    remote_command: &'a str,
}

/// Executes the remote run flow using the provided backend and syncer.
pub struct RunOrchestrator<B, R: CommandRunner> {
    /// Backend that creates, waits for, and destroys the instance.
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
    pub(super) fn report_created(&self, handle: &InstanceHandle, request: &InstanceRequest) {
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
    /// The remote exit code is returned even when non-zero. Every resolved
    /// outcome attempts teardown; cancellation, a panic or a signal can end
    /// the scope before it runs, and a failed cache detach deliberately
    /// retains the instance without a delete attempt. When teardown fails the
    /// error is surfaced even if the remote command succeeded. In that case
    /// [`RunError::completed_run`] and [`RunError::exit_code`] still expose
    /// the completed workload and its status.
    ///
    /// # Errors
    ///
    /// Returns [`RunError`] when provisioning, readiness checks,
    /// synchronization, remote execution, or teardown fail.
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
    /// A teardown failure after the workload completed is
    /// [`RunError::Teardown`], carrying the completed run so its measurements
    /// are not discarded.
    pub async fn execute_observed(
        &self,
        request: &InstanceRequest,
        source: &Utf8Path,
        remote_command: &str,
    ) -> Result<ObservedRun, RunError<B::Error>> {
        let (handle, observed) = self.execute_phases(request, source, remote_command).await?;
        let mut teardown = async |instance, _cause| self.destroy_observed(instance).await;
        match provisioned::release(handle, &mut teardown).await {
            Ok(()) => Ok(observed),
            Err(failure) => Err(failure.into_error(
                |_teardown, impossible: Infallible| match impossible {},
                |(), teardown_error| RunError::Teardown {
                    completed: Some(Box::new(observed)),
                    source: teardown_error,
                },
            )),
        }
    }

    /// Runs every phase between readiness and teardown.
    ///
    /// Split from [`RunOrchestrator::execute_observed`] so the sequence reads
    /// as one list of phases. No step destroys the instance: a resolved error
    /// leaves the work closure and the provisioned scope runs teardown once.
    async fn prepare_and_run(
        &self,
        phase: &RunPhase<'_>,
    ) -> Result<ObservedRun, RunError<B::Error>> {
        self.mount_volume_if_needed(phase.networking, phase.request)?;
        let dest = self.syncer.destination_for(phase.networking);
        self.sync(phase.source, &dest)?;
        if phase.request.cloud_init_user_data.is_some() {
            self.wait_for_cloud_init(phase.networking).await?;
        }
        let pre = self.run_hook(phase.networking, self.pre_workload_command.as_deref())?;
        let output = self.run_remote(phase.networking, phase.remote_command)?;
        let post = self.run_hook(phase.networking, self.post_workload_command.as_deref())?;
        Ok(ObservedRun {
            output,
            pre_stdout: pre.as_ref().map(|capture| capture.stdout.clone()),
            pre_stdout_truncated: pre.is_some_and(|capture| capture.truncated),
            post_stdout: post.as_ref().map(|capture| capture.stdout.clone()),
            post_stdout_truncated: post.is_some_and(|capture| capture.truncated),
        })
    }

    /// Runs an optional hook command.
    ///
    /// A hook that is not configured is not run at all: there is no empty
    /// command and no extra round trip. Teardown is left to the provisioned
    /// scope, so this helper only classifies the hook's own failure. The
    /// capture's truncation flag is returned alongside its text so a consumer
    /// that needs the whole output can reject a truncated capture rather than
    /// misread a tail.
    fn run_hook(
        &self,
        networking: &InstanceNetworking,
        hook: Option<&str>,
    ) -> Result<Option<HookCapture>, RunError<B::Error>> {
        let Some(command) = hook else {
            return Ok(None);
        };
        match self
            .syncer
            .run_remote_raw_with_env(networking, command, self.env.as_ref())
        {
            // A hook that exits non-zero has not done its job: its output may
            // be a partial probe or no probe at all, and a benchmark must not
            // record a measurement the hook did not make.
            Ok(output) if output.exit_code == Some(0) => Ok(Some(HookCapture {
                stdout: output.stdout,
                truncated: output.stdout_truncated,
            })),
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
                let message = err.to_string();
                Err(RunError::Remote {
                    message,
                    source: err,
                })
            }
            Err(err) => {
                let message = err.to_string();
                Err(RunError::Remote {
                    message,
                    source: err,
                })
            }
        }
    }
}
