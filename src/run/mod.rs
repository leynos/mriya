//! Orchestrates end-to-end remote runs over SSH.
//!
//! The run workflow provisions an instance via a backend, waits for TCP
//! reachability and then authenticated SSH readiness, synchronizes the local
//! workspace, executes a remote command using the system `ssh` client, and
//! tears the instance down. Remote exit codes are preserved so callers observe
//! the same status locally.

use std::{fmt::Display, sync::Arc, time::Duration};

use camino::Utf8Path;
use mockable::{DefaultEnv, Env};

mod error;
mod lifecycle;
mod observation;
mod phases;
mod steps;
#[cfg(test)]
mod steps_tests;
mod unmount;

pub use error::RunError;
pub use lifecycle::CleanupToken;

use crate::{
    backend::{Backend, InstanceHandle, InstanceNetworking, InstanceRequest},
    bench::observe::{NoopObserver, RunObserver},
    provisioning::ProvisioningReporter,
    readiness::AccessReadiness,
    sync::{CommandRunner, RemoteCommandOutput, Syncer},
    volume::VolumeBackend,
};

/// Delay between checks for the cloud-init completion marker.
const CLOUD_INIT_POLL_INTERVAL: Duration = Duration::from_secs(2);
/// Total time to wait for cloud-init to finish (ten minutes).
const CLOUD_INIT_WAIT_TIMEOUT: Duration = Duration::from_secs(600);

/// The inputs one run's phases need after readiness is established.
///
/// Grouped so the phase sequence takes one argument rather than five, and so a
/// future phase cannot be added without deciding what it needs.
struct RunPhase<'a> {
    /// The instance the phases act on.
    handle: &'a InstanceHandle,
    /// How to reach it.
    networking: &'a InstanceNetworking,
    /// The request that created it.
    request: &'a InstanceRequest,
    /// The workspace to synchronize.
    source: &'a Utf8Path,
    /// The command to run.
    remote_command: &'a str,
}

/// Instance references shared by the steps after provisioning.
#[derive(Clone, Copy)]
pub(super) struct ProvisionedInstance<'a> {
    /// Server created for this run.
    pub(super) handle: &'a InstanceHandle,
    /// Configured cache volume, when one was attached.
    pub(super) volume_id: Option<&'a str>,
}

/// A provisioned instance plus its reachable networking details.
#[derive(Clone, Copy)]
pub(super) struct StepContext<'a> {
    /// Instance created for this run.
    pub(super) instance: ProvisionedInstance<'a>,
    /// Public address and port used for SSH.
    pub(super) networking: &'a InstanceNetworking,
}

/// Cache mount verified before the user command runs.
#[derive(Clone, Debug)]
pub(super) struct VerifiedCache {
    /// Guest device path the mount script resolved and verified.
    pub(super) device: String,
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
    /// Backend that creates, waits for, and destroys the instance.
    pub(super) backend: B,
    /// Syncer used for workspace transfer and remote command execution.
    pub(super) syncer: Syncer<R>,
    /// Delay between cloud-init completion checks.
    pub(super) cloud_init_poll_interval: Duration,
    /// Time allowed for cloud-init before a `ProvisioningTimeout` error.
    pub(super) cloud_init_wait_timeout: Duration,
    /// Policy governing the authenticated SSH readiness gate.
    ///
    /// The defaults match the Scaleway backend's TCP readiness settings, so a
    /// run that used to become ready within its existing budget still does.
    pub(super) access_readiness: AccessReadiness,
    /// Environment used for identity expansion.
    ///
    /// Production constructors install [`DefaultEnv`]; a caller can inject a
    /// fixed environment with [`Self::with_env`].
    pub(super) env: Box<dyn Env>,
    /// Receives the phase timings of each run.
    ///
    /// Defaults to [`NoopObserver`], so a caller that does not ask for
    /// observation gets the same behaviour, the same return values, and the
    /// same phase order as before this field existed.
    pub(super) observer: Box<dyn RunObserver>,
    /// Optional remote command run immediately before the workload.
    ///
    /// `None` on every ordinary run, which is why `mriya run` makes exactly the
    /// same remote calls it always did. A benchmark sets it to a probe command
    /// so the record can state what the guest actually provided.
    pub(super) pre_workload_command: Option<String>,
    /// Optional remote command run immediately after the workload.
    pub(super) post_workload_command: Option<String>,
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
    ///
    /// # Parameters
    ///
    /// - `backend`: provisions, waits for and tears down the instance.
    /// - `syncer`: transfers the workspace and runs remote commands.
    ///
    /// # Returns
    ///
    /// A new orchestrator with the default cloud-init timing.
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
    /// The remote exit code is returned even when non-zero. Teardown is
    /// attempted for every resolved outcome; when teardown fails the error is
    /// surfaced even if the remote command succeeded. Cancelling the future
    /// after the instance is allocated can drop cleanup before it starts, and
    /// cancelling while `teardown_observed` is awaited can interrupt cleanup
    /// after it has started but before the provider confirms deletion. Either
    /// way the provider may never confirm the instance is gone and it may keep
    /// billing. A caller that needs that confirmation must not cancel once
    /// provisioning has begun.
    ///
    /// # Parameters
    ///
    /// - `request`: instance and cache-volume settings for the run.
    /// - `source`: local workspace transferred to the guest.
    /// - `remote_command`: command executed on the guest.
    ///
    /// # Returns
    ///
    /// The workload's [`RemoteCommandOutput`], without any optional pre- or
    /// post-workload probe output.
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
    /// # Parameters
    ///
    /// - `request`: instance and cache-volume settings for the run.
    /// - `source`: local workspace transferred to the guest.
    /// - `remote_command`: command executed on the guest.
    ///
    /// # Returns
    ///
    /// The workload output together with the optional pre- and post-workload
    /// probe outputs, which are `None` when the corresponding hook is not
    /// configured.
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
        let (cleanup, observed) = self.execute_phases(request, source, remote_command).await?;
        match self.teardown_observed(cleanup).await {
            Ok(()) => Ok(observed),
            // Both cleanup failures keep the completed workload so the remote
            // exit status stays reportable even though the run failed.
            Err(RunError::Teardown {
                stage: teardown_stage,
                source: teardown_source,
                ..
            }) => Err(RunError::Teardown {
                completed: Some(Box::new(observed)),
                stage: teardown_stage,
                source: teardown_source,
            }),
            Err(RunError::Unmount {
                message: unmount_message,
                source: unmount_source,
                stage: unmount_stage,
                ..
            }) => Err(RunError::Unmount {
                message: unmount_message,
                source: unmount_source,
                stage: unmount_stage,
                completed: Some(Box::new(observed)),
            }),
            Err(other) => Err(other),
        }
    }
}
