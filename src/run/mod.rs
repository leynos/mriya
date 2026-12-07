//! Orchestrates end-to-end remote runs over SSH.
//!
//! The run workflow provisions an instance via a backend, waits for SSH
//! readiness, synchronizes the local workspace, executes a remote command
//! using the system `ssh` client, and tears the instance down. Remote exit
//! codes are preserved so callers observe the same status locally.

use std::{fmt::Display, sync::Arc, time::Duration};

use camino::Utf8Path;

mod builder;
mod compare;
mod compare_finish;
mod compare_prepare;
mod compare_support;
mod error;
mod gate;
pub mod host;
mod lifecycle;
mod observation;
mod phases;
mod prepare;
pub mod record;
#[cfg(test)]
#[path = "record_tests.rs"]
mod record_tests;
mod schedule;
mod teardown_note;
mod types;

pub use compare::{PairedArm, PairedOutcome, PairedRequest};
pub use error::RunError;
pub use gate::{Cancellation, RunGate, RunStop};
pub use host::{HOST_PROBE_COMMAND, HostProbe, parse_host_probe, probe_host};
pub use record::RunRecorder;
pub use schedule::{PairedArmSchedule, ScheduledInvocation};
pub use types::{ObservedRun, RunInputs};
pub(crate) use types::{RunPhase, VolumePhase};

use crate::{
    backend::{Backend, InstanceHandle, InstanceRequest},
    bench::observe::RunObserver,
    provenance::RunStatus,
    provisioning::ProvisioningReporter,
    sync::{CommandRunner, RemoteCommandOutput, Syncer},
};

/// Delay between checks for the cloud-init completion marker.
const CLOUD_INIT_POLL_INTERVAL: Duration = Duration::from_secs(2);
/// Total time to wait for cloud-init to finish (ten minutes).
const CLOUD_INIT_WAIT_TIMEOUT: Duration = Duration::from_secs(600);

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
    env: Box<dyn mockable::Env>,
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
    clock: &'static dyn crate::provenance::Clock,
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

    /// Runs the end-to-end workflow and returns the remote command output.
    ///
    /// The remote exit code is returned even when non-zero. Teardown is
    /// always attempted; when teardown fails the error is surfaced even if
    /// the remote command succeeded.
    ///
    /// # Errors
    ///
    /// Returns [`RunError`] when provisioning, readiness checks,
    /// synchronization, remote execution, or teardown fail.
    pub async fn execute(
        &self,
        request: &crate::backend::InstanceRequest,
        source: &Utf8Path,
        remote_command: &str,
    ) -> Result<RemoteCommandOutput, RunError<B::Error>> {
        self.execute_inputs(&RunInputs {
            request,
            source,
            remote_command,
            staged: false,
        })
        .await
    }

    /// Runs the workflow from an explicit [`RunInputs`].
    ///
    /// # Errors
    ///
    /// Returns the same failures as [`RunOrchestrator::execute`].
    pub async fn execute_inputs(
        &self,
        inputs: &RunInputs<'_>,
    ) -> Result<RemoteCommandOutput, RunError<B::Error>> {
        let observed = self.execute_observed_inputs(inputs).await?;
        match observed.output.wrapper {
            crate::sync::WrapperOutcome::DeadlineExceeded => {
                let stop = self.gate.stop().unwrap_or(RunStop::Expired);
                return Err(stop.into_error(stop.message("during the workload")));
            }
            crate::sync::WrapperOutcome::WrapperFailed => {
                return Err(RunError::WrapperFailed {
                    message: String::from("the guest deadline wrapper could not run the workload"),
                });
            }
            crate::sync::WrapperOutcome::WorkloadFinished => {}
        }
        Ok(observed.output)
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
        request: &crate::backend::InstanceRequest,
        source: &Utf8Path,
        remote_command: &str,
    ) -> Result<ObservedRun, RunError<B::Error>> {
        self.execute_observed_inputs(&RunInputs {
            request,
            source,
            remote_command,
            staged: false,
        })
        .await
    }

    /// Runs the workflow from an explicit [`RunInputs`].
    ///
    /// # Errors
    ///
    /// Returns the same failures as [`RunOrchestrator::execute_observed`].
    pub async fn execute_observed_inputs(
        &self,
        inputs: &RunInputs<'_>,
    ) -> Result<ObservedRun, RunError<B::Error>> {
        self.execute_inner(inputs, None).await
    }

    /// Runs the workflow while recording its facts into `recorder`.
    ///
    /// The record is populated as each fact becomes known, and the final
    /// outcome is written on both success and failure. The orchestrator does
    /// not persist the manifest: the caller owns the path and writes it after
    /// this returns, so a filesystem failure cannot change the run's result.
    ///
    /// # Errors
    ///
    /// Returns [`RunError`] for the same reasons
    /// [`RunOrchestrator::execute`] does.
    pub async fn execute_recorded(
        &self,
        inputs: &RunInputs<'_>,
        recorder: &mut RunRecorder<'_>,
    ) -> Result<RemoteCommandOutput, RunError<B::Error>> {
        recorder.record_request(inputs.request, self.syncer.config(), |kind| {
            self.backend.volume_type_name(kind)
        });
        if let Some(stop) = self.gate.stop() {
            let message = stop.message("before provisioning");
            recorder.finish(
                crate::provenance::OutcomeRecord::new(stop.status(), None, Some(message.clone())),
                self.clock,
            );
            return Err(stop.into_error(message));
        }
        match self.execute_inner(inputs, Some(&mut *recorder)).await {
            Ok(observed) => {
                // The bounded wrapper reports its own outcome separately from
                // the workload's status, so neither a deadline stop nor a
                // wrapper failure is recorded as the workload's failure.
                if let Some(error) = self.record_wrapper_outcome(recorder, &observed.output) {
                    return Err(error);
                }
                let exit_code = observed.output.exit_code;
                let status = if exit_code == Some(0) {
                    RunStatus::Completed
                } else {
                    RunStatus::CommandFailed
                };
                recorder.finish(
                    crate::provenance::OutcomeRecord::new(status, exit_code, None),
                    self.clock,
                );
                Ok(observed.output)
            }
            Err(err) => {
                let status = err.status();
                recorder.finish(
                    crate::provenance::OutcomeRecord::new(
                        status,
                        None,
                        Some(err.manifest_message()),
                    ),
                    self.clock,
                );
                Err(err)
            }
        }
    }

    /// Records the wrapper's own outcome, returning the error it implies.
    ///
    /// A workload result leaves no error; a deadline stop or wrapper failure
    /// is recorded against the run and returned so the caller does not report
    /// the wrapper's sentinel as the workload's exit status.
    fn record_wrapper_outcome(
        &self,
        recorder: &mut RunRecorder<'_>,
        output: &RemoteCommandOutput,
    ) -> Option<RunError<B::Error>> {
        match output.wrapper {
            crate::sync::WrapperOutcome::WorkloadFinished => None,
            crate::sync::WrapperOutcome::DeadlineExceeded => {
                let stop = self.gate.stop().unwrap_or(RunStop::Expired);
                let message = stop.message("during the workload");
                recorder.finish(
                    crate::provenance::OutcomeRecord::new(
                        stop.status(),
                        Some(1),
                        Some(message.clone()),
                    ),
                    self.clock,
                );
                Some(stop.into_error(message))
            }
            crate::sync::WrapperOutcome::WrapperFailed => {
                let message = String::from(crate::run::error::WRAPPER_FAILED_REASON);
                recorder.finish(
                    crate::provenance::OutcomeRecord::new(
                        RunStatus::Failed,
                        None,
                        Some(message.clone()),
                    ),
                    self.clock,
                );
                Some(RunError::WrapperFailed { message })
            }
        }
    }

    /// Runs the phases and tears down, optionally recording both halves.
    async fn execute_inner(
        &self,
        inputs: &RunInputs<'_>,
        mut recorder: Option<&mut RunRecorder<'_>>,
    ) -> Result<ObservedRun, RunError<B::Error>> {
        let (handle, observed) = self
            .execute_phases_inner(inputs, recorder.as_deref_mut())
            .await?;
        match self.teardown_observed(handle).await {
            Ok(()) => {
                if let Some(active) = recorder.as_deref_mut() {
                    active.record_teardown(true, None, self.clock);
                }
                Ok(observed)
            }
            Err(err) => {
                // Provider text stays out of the manifest; the operator still
                // sees it on stderr.
                teardown_note::report_teardown_failure(&err);
                let note = String::from(crate::run::error::TEARDOWN_FAILED_NOTE);
                if let Some(active) = recorder {
                    active.record_teardown(false, Some(note), self.clock);
                }
                Err(teardown_note::teardown_failure_error(err, &observed.output))
            }
        }
    }
}
