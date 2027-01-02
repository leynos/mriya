//! Cloud-init readiness polling for the run orchestrator.
//!
//! The wait is bounded by a deadline: no probe starts after it, and each probe
//! is wrapped in a remote `timeout` so one answer cannot outlive the window.

use std::{fmt::Display, time::Instant};

use tokio::time::sleep;

use super::{
    RunOrchestrator,
    RunStop,
    StepFailure,
    error::RunError,
    support::{check_cancelled, check_gate},
};
use crate::{
    backend::{Backend, InstanceNetworking},
    bench::{observe::Observation, record::PhaseKind},
    cancel::Cancellation,
    sync::{BoundedRemoteCommand, CommandRunner, SyncError, WrapperOutcome},
};

impl<B, R> RunOrchestrator<B, R>
where
    B: Backend,
    B::Error: Display + Send + Sync + std::error::Error + 'static,
    R: CommandRunner,
{
    /// Polls for cloud-init's `boot-finished` marker until it appears, the
    /// timeout elapses, the run gate fires, or a signal arrives.
    ///
    /// For example, the marker `/var/lib/cloud/instance/boot-finished`
    /// appearing ends the wait successfully, while the deadline passing reports
    /// [`RunError::ProvisioningTimeout`].
    pub(super) async fn wait_for_cloud_init(
        &self,
        networking: &InstanceNetworking,
        cancellation: &Cancellation,
    ) -> Result<(), StepFailure<B::Error>> {
        // Cloud-init readiness is part of bootstrap: it is the guest still
        // becoming usable. The observation ends before failure cleanup, so
        // teardown is not counted as bootstrap time.
        self.observer
            .observe(Observation::PhaseStarted(PhaseKind::Bootstrap));
        let started = Instant::now();
        let outcome = self.poll_cloud_init(networking, cancellation).await;
        self.observer.observe(Observation::PhaseFinished {
            phase: PhaseKind::Bootstrap,
            duration: started.elapsed(),
            succeeded: outcome.is_ok(),
        });
        outcome
    }

    /// Polls for the completion marker until it appears, the deadline passes,
    /// the gate fires, or a signal arrives.
    ///
    /// The wait deadline and sleep use Tokio's clock, so a test on a paused
    /// runtime can drive the timeout without waiting in real time.
    async fn poll_cloud_init(
        &self,
        networking: &InstanceNetworking,
        cancellation: &Cancellation,
    ) -> Result<(), StepFailure<B::Error>> {
        let deadline = tokio::time::Instant::now() + self.cloud_init_wait_timeout;
        let probe_deadline = Instant::now() + self.cloud_init_wait_timeout;
        let cloud_init_finished_marker = "/var/lib/cloud/instance/boot-finished";
        let command = format!("sudo test -f {cloud_init_finished_marker}");

        loop {
            check_gate(&self.gate, "during the cloud-init wait")?;
            check_cancelled(cancellation)?;
            if self.probe_cloud_init(networking, &command, probe_deadline)? {
                return Ok(());
            }

            let now = tokio::time::Instant::now();
            if now >= deadline {
                return Err(self.cloud_init_timeout_error());
            }
            // Never sleep past the deadline: a two-second interval with a
            // one-second budget must not extend the wait to two seconds.
            tokio::select! {
                () = sleep(self.cloud_init_poll_interval.min(deadline - now)) => {}
                _signal = cancellation.cancelled() => {
                    return Err(StepFailure::Cancelled);
                }
            }
        }
    }
}

impl<B, R> RunOrchestrator<B, R>
where
    B: Backend,
    B::Error: Display + Send + Sync + std::error::Error + 'static,
    R: CommandRunner,
{
    /// Builds the timeout failure for a wait that outlived its budget.
    ///
    /// Both the expired loop and a probe the deadline stopped share this
    /// error, because neither produced an exit code to report as a failure.
    fn cloud_init_timeout_error(&self) -> StepFailure<B::Error> {
        StepFailure::Error(RunError::ProvisioningTimeout {
            message: format!(
                "cloud-init did not finish within {} seconds",
                self.cloud_init_wait_timeout.as_secs()
            ),
        })
    }

    /// Runs one cloud-init probe bounded by the wait's original deadline.
    ///
    /// The probe is a blocking SSH call, so a bound on the following sleep
    /// alone would let a probe that started inside the window answer long after
    /// it closed. Passing the absolute deadline rather than a freshly derived
    /// remaining duration means work spent before this call cannot extend the
    /// wait past when it was declared to end. A probe cut off at the bound has
    /// no exit code, so it is reported as the provisioning timeout rather than
    /// as a provisioning failure. A wrapper stop or failure keeps its own
    /// classification so the run is not reported as a provisioning failure.
    fn probe_cloud_init(
        &self,
        networking: &InstanceNetworking,
        command: &str,
        deadline: Instant,
    ) -> Result<bool, StepFailure<B::Error>> {
        let call = BoundedRemoteCommand { command, deadline };
        match self
            .syncer
            .run_remote_raw_until_with_env(networking, &call, self.env.as_ref())
        {
            Ok(output) => match output.wrapper {
                WrapperOutcome::WorkloadFinished => Ok(matches!(output.exit_code, Some(0))),
                WrapperOutcome::DeadlineExceeded => Err(StepFailure::Error(
                    RunStop::Expired
                        .into_error(RunStop::Expired.message("during the cloud-init wait")),
                )),
                WrapperOutcome::WrapperFailed => Err(StepFailure::Error(RunError::WrapperFailed {
                    message: String::from(super::error::WRAPPER_FAILED_REASON),
                })),
            },
            Err(SyncError::DeadlineExceeded { .. }) => Err(self.cloud_init_timeout_error()),
            Err(error) => Err(StepFailure::Error(RunError::Provisioning {
                message: error.to_string(),
                source: error,
            })),
        }
    }
}
