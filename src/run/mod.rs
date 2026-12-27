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

use std::{
    fmt::Display,
    sync::Arc,
    time::{Duration, Instant},
};

use mockable::Env;

mod builder;
#[cfg(test)]
#[path = "builder_tests.rs"]
mod builder_tests;
mod cancel_error;
mod cloud_init_wait;
mod compare;
mod compare_finish;
mod compare_invocation;
mod compare_prepare;
mod compare_support;
mod compare_teardown;
mod deadline;
mod destination;
mod error;
mod execution;
mod finish;
mod flow;
mod gate;
pub mod host;
mod mount;
mod observation;
mod phases;
#[cfg(test)]
#[path = "phases_tests.rs"]
mod phases_tests;
pub mod record;
#[cfg(test)]
#[path = "record_tests.rs"]
mod record_tests;
mod schedule;
mod support;
mod teardown_note;

pub use cancel_error::RunCancellation;
pub use compare::{PairedArm, PairedOutcome, PairedRequest};
pub use deadline::{
    DEFAULT_COMMAND_LIFETIME,
    RequestDeadlineError,
    default_command_deadline,
    request_deadline,
};
pub use error::{RunCleanupFailure, RunError, RunOutcome, RunWarning};
pub use gate::{MonotonicClock, RunGate, RunStop, SYSTEM_MONOTONIC_CLOCK, SystemMonotonicClock};
pub use host::{HOST_PROBE_COMMAND, HostProbe, HostProbeError, parse_host_probe, probe_host};
pub use record::RunRecorder;
pub use schedule::{PairedArmSchedule, ScheduledInvocation};

use crate::{
    backend::{Backend, InstanceHandle, InstanceNetworking, InstanceRequest},
    bench::observe::RunObserver,
    cancel::Cancellation,
    cleanup::{CleanupFailure, CleanupReport},
    ownership::ResourceLedger,
    provisioning::ProvisioningReporter,
    readiness::AccessReadiness,
    sync::{CommandRunner, RemoteCommandOutput, Syncer, WorkspaceSource},
    volume::VolumeBackend,
};

/// Delay between checks for the cloud-init completion marker.
const CLOUD_INIT_POLL_INTERVAL: Duration = Duration::from_secs(2);
/// Total time to wait for cloud-init to finish (ten minutes).
const CLOUD_INIT_WAIT_TIMEOUT: Duration = Duration::from_secs(600);

/// Whether a caller already resolved the request expiry for a comparison.
///
/// The three states are distinct: an orchestrator built without a supplied
/// expiry must resolve it from its own clock, whereas a caller that resolved
/// the expiry as absent must not resolve it again when the wall-clock second
/// changes.
#[derive(Clone, Copy, Debug, Default)]
pub(super) enum SuppliedRequestDeadline {
    /// Resolve the request expiry from the orchestrator's clock.
    #[default]
    Unresolved,
    /// The request declares no expiry.
    ResolvedNone,
    /// The request expires at this instant.
    Resolved(Instant),
}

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
    /// Whether `source` is a staged tree whose exact contents are transferred.
    ///
    /// A staged tree is synced exactly after the destination is checked
    /// against the cache mount; an unstaged working tree keeps the
    /// `.gitignore` filter.
    pub staged: bool,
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
    /// Production constructors install `DefaultEnv`; a caller can inject a
    /// fixed environment with [`RunOrchestrator::with_env`].
    env: Arc<dyn Env>,
    /// Receives the phase timings of each run.
    ///
    /// Defaults to [`crate::bench::observe::NoopObserver`], so a caller that does not ask for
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
    /// The declared lifetime and cancellation state for this run.
    ///
    /// The default gate never stops, so a benchmark or test orchestrator that
    /// does not declare a lifetime keeps its previous behaviour.
    gate: RunGate,
    /// Wall-clock source for every timestamp the run records.
    ///
    /// Production uses the system clock; a test can supply a fixed source so
    /// it asserts the value a manifest carries rather than only its presence.
    clock: Arc<dyn crate::provenance::Clock>,
    /// Request expiry resolved once for a comparison, when the caller has
    /// already resolved it.
    resolved_request_deadline: SuppliedRequestDeadline,
}

impl<B, R> RunOrchestrator<B, R>
where
    B: Backend + VolumeBackend,
    B::Error: Display + Send + Sync + std::error::Error + 'static,
    R: CommandRunner,
{
    /// Installs the declared lifetime and cancellation state for this run.
    ///
    /// For example, a gate whose deadline is ten minutes away stops the run
    /// before the next lifecycle step once that deadline passes, and a gate
    /// whose cancellation flag is set stops it at the same point.
    #[must_use]
    pub fn with_gate(mut self, gate: RunGate) -> Self {
        self.gate = gate;
        self
    }

    /// Returns the gate this orchestrator consults.
    #[must_use]
    pub const fn gate(&self) -> &RunGate { &self.gate }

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

    /// Returns the cancellation view a scratch run should use.
    ///
    /// A scratch run shares the gate's cancellation view when listeners were
    /// installed, so a signal still stops a run that holds no durable ledger.
    pub(super) fn scratch_cancellation(&self) -> Cancellation {
        self.gate
            .cancellation()
            .cloned()
            .unwrap_or_else(Cancellation::never)
    }

    /// Runs an optional hook command.
    ///
    /// A hook that is not configured is not run at all: there is no empty
    /// command and no extra round trip. The wrapper's own outcome is checked
    /// before the exit status, because its sentinel is not a status the hook
    /// reported.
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
            Ok(output) => {
                support::classify_hook_output(output, self.syncer.config().ssh_bin.as_str())
                    .map_err(StepFailure::Error)
            }
            Err(err) => support::classify_hook_failure(err).map_err(StepFailure::Error),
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
