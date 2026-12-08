//! Waiting for cloud-init and classifying its failures.

use std::time::Instant;

use tokio::time::sleep;

use super::{RunOrchestrator, TeardownTarget, VolumePhase};
use crate::{
    backend::{Backend, InstanceNetworking},
    bench::{observe::Observation, record::PhaseKind},
    run::{RunError, RunRecorder, RunStop},
    sync::{CommandRunner, RemoteCommandOutput, SyncError},
};

/// Reports whether one cloud-init probe found the completion marker.
///
/// The guest stopping the probe at the lifetime ends the wait immediately:
/// polling again would only repeat the same stop.
fn cloud_init_finished(
    result: Result<RemoteCommandOutput, SyncError>,
) -> Result<bool, CloudInitFailure> {
    match result {
        Ok(output) if output.wrapper == crate::sync::WrapperOutcome::DeadlineExceeded => {
            Err(CloudInitFailure::Stopped(RunStop::Expired))
        }
        Ok(output) if output.wrapper == crate::sync::WrapperOutcome::WrapperFailed => {
            Err(CloudInitFailure::WrapperFailed)
        }
        Ok(output) => Ok(output.exit_code == Some(0)),
        Err(err) => Err(CloudInitFailure::Command(err)),
    }
}

/// Why cloud-init polling did not finish.
enum CloudInitFailure {
    /// A poll command could not run.
    Command(SyncError),
    /// The wait timed out before the marker appeared.
    Timeout,
    /// The run gate fired during the wait.
    Stopped(RunStop),
    /// The guest deadline wrapper could not run the probe.
    WrapperFailed,
}

impl<B, R> RunOrchestrator<B, R>
where
    B: Backend + crate::volume::VolumeBackend,
    B::Error: std::fmt::Display + Send + Sync + std::error::Error + 'static,
    R: CommandRunner,
{
    /// Polls for cloud-init's `boot-finished` marker until it appears or the
    /// timeout elapses.
    ///
    /// A failure to run the check, or a timeout, destroys the instance.
    ///
    /// For example, the marker `/var/lib/cloud/instance/boot-finished`
    /// appearing ends the wait successfully, while the deadline passing
    /// destroys the instance and reports the timeout.
    pub(in crate::run) async fn wait_for_cloud_init(
        &self,
        phase: &VolumePhase<'_>,
        recorder: Option<&mut RunRecorder<'_>>,
    ) -> Result<(), RunError<B::Error>> {
        // Cloud-init readiness is part of bootstrap: it is the guest still
        // becoming usable, and the protocol times it there rather than opening
        // an eighth phase for a wait that only some runs perform. The
        // observation ends before failure cleanup, so teardown is not counted
        // as bootstrap time.
        self.observer
            .observe(Observation::PhaseStarted(PhaseKind::Bootstrap));
        let started = Instant::now();
        let outcome = self.poll_cloud_init(phase.networking).await;
        let succeeded = outcome.is_ok();
        self.observer.observe(Observation::PhaseFinished {
            phase: PhaseKind::Bootstrap,
            duration: started.elapsed(),
            succeeded,
        });
        match outcome {
            Ok(()) => Ok(()),
            Err(failure) => Err(self.cloud_init_failure(phase, failure, recorder).await),
        }
    }

    /// Destroys the instance after a failed cloud-init wait and builds the
    /// matching error.
    async fn cloud_init_failure(
        &self,
        phase: &VolumePhase<'_>,
        failure: CloudInitFailure,
        recorder: Option<&mut RunRecorder<'_>>,
    ) -> RunError<B::Error> {
        let target = TeardownTarget::new(phase.handle, phase.request.volume_id.as_deref());
        match failure {
            CloudInitFailure::Command(err) => {
                let stopped_at_deadline = matches!(&err, SyncError::DeadlineExceeded { .. });
                let message = self.destroy_with_note(&target, &err, recorder).await;
                if stopped_at_deadline {
                    RunStop::Expired.into_error(message)
                } else {
                    RunError::Provisioning {
                        message,
                        source: err,
                    }
                }
            }
            CloudInitFailure::Timeout => {
                let timeout_message = format!(
                    "cloud-init did not finish within {} seconds",
                    self.cloud_init_wait_timeout.as_secs()
                );
                let message = self
                    .destroy_with_note(&target, &timeout_message, recorder)
                    .await;
                RunError::ProvisioningTimeout { message }
            }
            CloudInitFailure::Stopped(stop) => {
                let stop_message = stop.message("during the cloud-init wait");
                let message = self
                    .destroy_with_note(&target, &stop_message, recorder)
                    .await;
                stop.into_error(message)
            }
            CloudInitFailure::WrapperFailed => {
                let reason = crate::run::error::WRAPPER_FAILED_REASON;
                let message = self.destroy_with_note(&target, &reason, recorder).await;
                RunError::WrapperFailed { message }
            }
        }
    }

    /// Polls for cloud-init's completion marker without destroying anything.
    ///
    /// Split from [`RunOrchestrator::wait_for_cloud_init`] so the observation
    /// ends before failure cleanup begins and teardown gets its own span.
    async fn poll_cloud_init(
        &self,
        networking: &InstanceNetworking,
    ) -> Result<(), CloudInitFailure> {
        let deadline = Instant::now() + self.cloud_init_wait_timeout;
        let cloud_init_finished_marker = "/var/lib/cloud/instance/boot-finished";
        let command = format!("sudo test -f {cloud_init_finished_marker}");

        while Instant::now() <= deadline {
            if let Some(stop) = self.gate.stop() {
                return Err(CloudInitFailure::Stopped(stop));
            }
            if cloud_init_finished(self.syncer.run_remote_with_env(
                networking,
                &command,
                self.env.as_ref(),
            ))? {
                return Ok(());
            }
            sleep(self.cloud_init_poll_interval).await;
        }

        Err(CloudInitFailure::Timeout)
    }
}
