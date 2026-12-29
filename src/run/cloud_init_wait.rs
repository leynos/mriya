//! Cloud-init readiness polling for the run orchestrator.
//!
//! The wait is bounded by a deadline: no probe starts after it, and each probe
//! is wrapped in a remote `timeout` so one answer cannot outlive the window.

use std::{fmt::Display, time::Instant};

use tokio::time::sleep;

use super::{HookContext, RunOrchestrator, StepFailure, error::RunError, support::check_cancelled};
use crate::{
    backend::{Backend, InstanceNetworking},
    bench::{observe::Observation, record::PhaseKind},
    cancel::Cancellation,
    run_control::{RunControl, StopReason},
    sync::{BoundedRemoteCommand, CommandRunner, ControlledCall, SyncError},
    volume::VolumeBackend,
};

impl<B, R> RunOrchestrator<B, R>
where
    B: Backend + VolumeBackend,
    B::Error: Display + Send + Sync + std::error::Error + 'static,
    R: CommandRunner,
{
    /// Polls for cloud-init's `boot-finished` marker until it appears or the
    /// timeout elapses.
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
    /// or a signal arrives.
    async fn poll_cloud_init(
        &self,
        networking: &InstanceNetworking,
        cancellation: &Cancellation,
    ) -> Result<(), StepFailure<B::Error>> {
        let deadline = self.cloud_init_deadline();
        let cloud_init_finished_marker = "/var/lib/cloud/instance/boot-finished";
        let command = format!("sudo test -f {cloud_init_finished_marker}");

        while Instant::now() <= deadline {
            check_cancelled(cancellation)?;
            if let Some(reason) = self.control.as_ref().and_then(RunControl::poll_stop) {
                return Err(stop_failure(reason, String::new()));
            }
            if self.probe_cloud_init(networking, &command, deadline)? {
                return Ok(());
            }

            let now = Instant::now();
            if now > deadline {
                break;
            }
            self.pause_cloud_init(cancellation, deadline, now).await?;
        }

        if let Some(reason) = self.control.as_ref().and_then(RunControl::poll_stop) {
            return Err(stop_failure(reason, String::new()));
        }
        Err(self.cloud_init_timeout_error(""))
    }

    /// Pauses between probes, respecting a shared control or cancellation.
    ///
    /// Never sleeps past `deadline`: a two-second interval with a one-second
    /// budget must not extend the wait to two seconds.
    async fn pause_cloud_init(
        &self,
        cancellation: &Cancellation,
        deadline: Instant,
        now: Instant,
    ) -> Result<(), StepFailure<B::Error>> {
        let pause = self.cloud_init_poll_interval.min(deadline - now);
        if let Some(control) = self.control.as_ref() {
            return control
                .sleep(pause)
                .await
                .map_or(Ok(()), |reason| Err(stop_failure(reason, String::new())));
        }
        tokio::select! {
            () = sleep(pause) => Ok(()),
            _signal = cancellation.cancelled() => Err(StepFailure::Cancelled),
        }
    }

    /// Returns the earlier of the cloud-init wait timeout and the run deadline.
    fn cloud_init_deadline(&self) -> Instant {
        let cloud_init = Instant::now() + self.cloud_init_wait_timeout;
        self.control
            .as_ref()
            .and_then(RunControl::deadline)
            .map_or(cloud_init, |run_deadline| run_deadline.min(cloud_init))
    }
}

impl<B, R> RunOrchestrator<B, R>
where
    B: Backend + VolumeBackend,
    B::Error: Display + Send + Sync + std::error::Error + 'static,
    R: CommandRunner,
{
    /// Builds the timeout failure for a wait that outlived its budget.
    ///
    /// Both the expired loop and a probe the deadline stopped share this
    /// error, because neither produced an exit code to report as a failure.
    fn cloud_init_timeout_error(&self, stop_note: &str) -> StepFailure<B::Error> {
        StepFailure::Error(RunError::ProvisioningTimeout {
            message: format!(
                "cloud-init did not finish within {} seconds{stop_note}",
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
    /// as a provisioning failure.
    fn probe_cloud_init(
        &self,
        networking: &InstanceNetworking,
        command: &str,
        deadline: Instant,
    ) -> Result<bool, StepFailure<B::Error>> {
        let result = self.control.as_ref().map_or_else(
            || {
                self.syncer
                    .run_remote_raw_until(networking, command, deadline)
            },
            |control| {
                self.syncer.run_remote_raw_until_controlled(
                    networking,
                    &BoundedRemoteCommand { command, deadline },
                    &ControlledCall::new(control, self.env.as_ref()),
                )
            },
        );
        match result {
            Ok(output) => Ok(matches!(output.exit_code, Some(0))),
            Err(SyncError::DeadlineExceeded { stop_note, .. }) => {
                if let Some(reason) = self.control.as_ref().and_then(RunControl::poll_stop) {
                    return Err(stop_failure(reason, stop_note));
                }
                Err(self.cloud_init_timeout_error(&stop_note))
            }
            Err(error @ SyncError::Cancelled { .. }) => Err(StepFailure::Error(
                self.classify_sync_error(error, HookContext::Provisioning),
            )),
            Err(error) => Err(StepFailure::Error(RunError::Provisioning {
                message: error.to_string(),
                source: error,
            })),
        }
    }
}

/// Builds the stop failure reported when the run ended during the wait.
fn stop_failure<E: std::error::Error + 'static>(
    reason: StopReason,
    stop_note: String,
) -> StepFailure<E> {
    StepFailure::Error(RunError::Stopped {
        reason,
        message: format!("cloud-init wait stopped because the run was {reason}{stop_note}"),
    })
}
