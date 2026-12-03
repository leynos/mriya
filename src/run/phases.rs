//! The individual phases of a run, each destroying the instance on failure.
//!
//! Every helper here either completes its phase or tears the instance down and
//! returns the error with the teardown outcome appended. Keeping them together
//! makes that invariant reviewable in one place: no helper may return an error
//! while leaving an instance running.

use std::{
    fmt::Display,
    time::{Duration, Instant},
};

use camino::Utf8Path;
use tokio::time::sleep;

use super::{RunError, RunOrchestrator};
use crate::{
    backend::{Backend, InstanceHandle, InstanceNetworking},
    bench::{observe::Observation, record::PhaseKind},
    readiness::AccessReadinessFailure,
    sync::{CommandRunner, RemoteCommandOutput, SyncError},
    teardown::append_teardown_note,
    volume::VolumeBackend,
};

/// Why cloud-init polling did not finish.
enum CloudInitFailure {
    /// A poll command could not run.
    Command(SyncError),
    /// The wait timed out before the marker appeared.
    Timeout,
}

/// Why the bootstrap readiness phase did not finish.
///
/// The two failures are kept apart because they mean different things: a
/// backend failure is about the instance or the provider, while an
/// authentication failure is about the key the configured user presents. Each
/// becomes its own [`RunError`] variant.
enum ReadinessFailure<BackendError> {
    /// The backend reported a failure before the instance became reachable.
    Backend(BackendError),
    /// The shared bootstrap budget expired during the backend wait.
    BackendTimeout {
        /// Total budget the bootstrap began with.
        budget: Duration,
    },
    /// SSH did not authenticate as the configured user.
    Authentication(AccessReadinessFailure),
}

impl<B, R> RunOrchestrator<B, R>
where
    B: Backend + VolumeBackend,
    B::Error: std::fmt::Display + Send + Sync + std::error::Error + 'static,
    R: CommandRunner,
{
    /// Waits for TCP reachability and then authenticated SSH, destroying the
    /// instance if either fails.
    ///
    /// The two waits share one `Bootstrap` observation because they are one
    /// readiness phase: a benchmark records the time the host took to become
    /// usable, not the time a port took to open.
    ///
    /// For example, a host whose port accepts connections before its key is
    /// installed proceeds past the backend wait and then retries authentication
    /// until the readiness policy's deadline.
    pub(super) async fn wait_for_ready_or_destroy(
        &self,
        handle: &InstanceHandle,
        volume_id: Option<&str>,
    ) -> Result<InstanceNetworking, RunError<B::Error>> {
        let readiness = self
            .observe_async(PhaseKind::Bootstrap, async {
                // One budget covers the TCP pre-gate and authentication, so a
                // host cannot spend the TCP budget and then a second one on
                // authentication.
                let bootstrap_started = tokio::time::Instant::now();
                let budget = self.access_readiness.budget();
                let networking = tokio::time::timeout(budget, self.backend.wait_for_ready(handle))
                    .await
                    .map_err(|_| ReadinessFailure::BackendTimeout { budget })?
                    .map_err(ReadinessFailure::Backend)?;
                let remaining = self
                    .access_readiness
                    .remaining_after(bootstrap_started.elapsed());
                self.syncer
                    .wait_for_authenticated_ssh_with_env(&networking, remaining, self.env.as_ref())
                    .await
                    .map_err(ReadinessFailure::Authentication)?;
                Ok::<InstanceNetworking, ReadinessFailure<B::Error>>(networking)
            })
            .await;

        match readiness {
            Ok(networking) => Ok(networking),
            Err(ReadinessFailure::Backend(err)) => {
                let message = self
                    .destroy_after_failure(handle, volume_id, err.to_string())
                    .await;
                Err(RunError::Wait {
                    message,
                    source: err,
                })
            }
            Err(ReadinessFailure::BackendTimeout { budget }) => {
                let note = format!(
                    "the shared bootstrap budget of {budget:?} expired before the instance became TCP-ready"
                );
                let message = self.destroy_after_failure(handle, volume_id, note).await;
                Err(RunError::BootstrapTimeout { message })
            }
            Err(ReadinessFailure::Authentication(err)) => {
                let message = self
                    .destroy_after_failure(handle, volume_id, err.to_string())
                    .await;
                Err(RunError::SshReadiness {
                    message,
                    source: err,
                })
            }
        }
    }

    /// Syncs the workspace to `dest`, destroying the instance if that fails.
    ///
    /// For example, a failed rsync returns the sync error with the teardown
    /// outcome appended, so a leaked instance is never reported as a plain
    /// sync failure.
    pub(super) async fn sync_or_destroy(
        &self,
        handle: &InstanceHandle,
        source: &Utf8Path,
        dest: &crate::sync::SyncDestination,
    ) -> Result<(), RunError<B::Error>> {
        let synced = self.observe_sync(PhaseKind::Sync, || {
            self.syncer.sync_with_env(source, dest, self.env.as_ref())
        });
        if let Err(err) = synced {
            let message = self.destroy_with_note(handle, &err).await;
            return Err(RunError::Sync {
                message,
                source: err,
            });
        }
        Ok(())
    }

    /// Runs `remote_command`, destroying the instance only if it could not be
    /// started.
    ///
    /// A non-zero exit code from the command is a successful result here.
    ///
    /// For example, a command exiting 7 returns that status in
    /// [`RemoteCommandOutput`], while a failure to start the command destroys
    /// the instance and returns the error text.
    pub(super) async fn run_remote_or_destroy(
        &self,
        handle: &InstanceHandle,
        networking: &InstanceNetworking,
        remote_command: &str,
    ) -> Result<RemoteCommandOutput, RunError<B::Error>> {
        match self.observe_sync(PhaseKind::RemoteExecution, || {
            self.syncer
                .run_remote_with_env(networking, remote_command, self.env.as_ref())
        }) {
            Ok(result) => Ok(result),
            Err(err) => {
                let message = self.destroy_with_note(handle, &err).await;
                Err(RunError::Remote {
                    message,
                    source: err,
                })
            }
        }
    }

    /// Polls for cloud-init's `boot-finished` marker until it appears or the
    /// timeout elapses.
    ///
    /// A failure to run the check, or a timeout, destroys the instance.
    ///
    /// For example, the marker `/var/lib/cloud/instance/boot-finished`
    /// appearing ends the wait successfully, while the deadline passing
    /// destroys the instance and reports the timeout.
    pub(super) async fn wait_for_cloud_init(
        &self,
        handle: &InstanceHandle,
        networking: &InstanceNetworking,
    ) -> Result<(), RunError<B::Error>> {
        // Cloud-init readiness is part of bootstrap: it is the guest still
        // becoming usable, and the protocol times it there rather than opening
        // an eighth phase for a wait that only some runs perform. The
        // observation ends before failure cleanup, so teardown is not counted
        // as bootstrap time.
        self.observer
            .observe(Observation::PhaseStarted(PhaseKind::Bootstrap));
        let started = Instant::now();
        let outcome = self.poll_cloud_init(networking).await;
        let succeeded = outcome.is_ok();
        self.observer.observe(Observation::PhaseFinished {
            phase: PhaseKind::Bootstrap,
            duration: started.elapsed(),
            succeeded,
        });
        match outcome {
            Ok(()) => Ok(()),
            Err(CloudInitFailure::Command(err)) => {
                let message = self.destroy_with_note(handle, &err).await;
                Err(RunError::Provisioning {
                    message,
                    source: err,
                })
            }
            Err(CloudInitFailure::Timeout) => {
                let timeout_message = format!(
                    "cloud-init did not finish within {} seconds",
                    self.cloud_init_wait_timeout.as_secs()
                );
                let message = self.destroy_with_note(handle, &timeout_message).await;
                Err(RunError::ProvisioningTimeout { message })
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
            let finished =
                match self
                    .syncer
                    .run_remote_with_env(networking, &command, self.env.as_ref())
                {
                    Ok(output) => matches!(output.exit_code, Some(0)),
                    Err(err) => return Err(CloudInitFailure::Command(err)),
                };

            if finished {
                return Ok(());
            }

            sleep(self.cloud_init_poll_interval).await;
        }

        Err(CloudInitFailure::Timeout)
    }

    /// Destroys the instance and returns `err` as text, with a note appended
    /// when the teardown also fails.
    ///
    /// For example, `destroy` failing yields `"<err> (teardown also failed:
    /// ...)"` rather than discarding the original error.
    pub(super) async fn destroy_with_note<E: Display>(
        &self,
        handle: &InstanceHandle,
        err: &E,
    ) -> String {
        // Cleanup after a failure is still teardown work, so the observer sees
        // its cost on every path rather than only on a clean run.
        let teardown_error = self
            .observe_async(PhaseKind::Teardown, self.backend.destroy(handle.clone()))
            .await
            .err();
        append_teardown_note(err.to_string(), teardown_error.as_ref())
    }

    /// Detaches a configured cache volume, then destroys the instance.
    ///
    /// Deleting an instance can delete an attached volume, so a configured
    /// cache is detached first. A failed detach retains the instance and
    /// reports why; the volume stays attached, so deleting the instance could
    /// destroy it.
    pub(super) async fn destroy_after_failure(
        &self,
        handle: &InstanceHandle,
        volume_id: Option<&str>,
        message: String,
    ) -> String {
        if let Some(cache_volume) = volume_id
            && let Err(detach) = self.backend.detach_volume(handle, cache_volume).await
        {
            return format!(
                "{message} (cache detach failed: {detach}; the instance was retained because \
                 its cache volume is still attached)"
            );
        }
        self.destroy_with_note(handle, &message).await
    }
}
