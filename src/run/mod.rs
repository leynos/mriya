//! Orchestrates end-to-end remote runs over SSH.
//!
//! The run workflow provisions an instance via a backend, waits for SSH
//! readiness, synchronizes the local workspace, executes a remote command
//! using the system `ssh` client, and tears the instance down. Remote exit
//! codes are preserved so callers observe the same status locally.

use std::{
    fmt::Display,
    sync::Arc,
    time::{Duration, Instant},
};

mod builder;
#[cfg(test)]
#[path = "builder_tests.rs"]
mod builder_tests;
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
mod gate;
pub mod host;
mod lifecycle;
mod mount;
mod observation;
mod phases;
#[cfg(test)]
#[path = "phases_tests.rs"]
mod phases_tests;
mod prepare;
pub mod record;
#[cfg(test)]
#[path = "record_tests.rs"]
mod record_tests;
mod schedule;
mod teardown_note;
mod types;

pub use compare::{PairedArm, PairedOutcome, PairedRequest};
pub use deadline::{
    DEFAULT_COMMAND_LIFETIME,
    RequestDeadlineError,
    default_command_deadline,
    request_deadline,
};
pub use error::RunError;
pub use gate::{
    Cancellation,
    MonotonicClock,
    RunGate,
    RunStop,
    SYSTEM_MONOTONIC_CLOCK,
    SystemMonotonicClock,
};
pub use host::{HOST_PROBE_COMMAND, HostProbe, HostProbeError, parse_host_probe, probe_host};
pub use record::RunRecorder;
pub use schedule::{PairedArmSchedule, ScheduledInvocation};
pub(crate) use types::RunPhase;
pub use types::{ObservedRun, RunInputs};

use crate::{
    backend::{Backend, InstanceHandle, InstanceRequest},
    bench::observe::RunObserver,
    provisioning::ProvisioningReporter,
    sync::{CommandRunner, Syncer},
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
    access_readiness: crate::readiness::AccessReadiness,
    /// Environment used for identity expansion.
    ///
    /// Production constructors install `DefaultEnv`; a caller can inject a
    /// fixed environment with [`RunOrchestrator::with_env`].
    env: Arc<dyn mockable::Env>,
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
    B: Backend + crate::volume::VolumeBackend,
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
}
