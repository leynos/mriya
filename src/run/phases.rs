//! The individual phases of a run.
//!
//! Every helper here reports its own failure and returns it. None of them
//! destroys the instance: a resolved error leaves the work closure, and the
//! provisioned scope runs teardown once for every outcome. Keeping that rule
//! here makes it visible that no phase can skip or duplicate cleanup.

use std::time::Instant;

use camino::Utf8Path;
use tokio::time::sleep;

use super::{RunError, RunOrchestrator};
use crate::{
    backend::{Backend, InstanceHandle, InstanceNetworking},
    bench::{observe::Observation, record::PhaseKind},
    bootstrap::{self, BootstrapFailure, BootstrapInputs},
    sync::{CommandRunner, RemoteCommandOutput, SyncDestination, SyncError},
    volume::VolumeBackend,
};

/// Why cloud-init polling did not finish.
enum CloudInitFailure {
    /// A poll command could not run.
    Command(SyncError),
    /// The wait timed out before the marker appeared.
    Timeout,
}

impl<B, R> RunOrchestrator<B, R>
where
    B: Backend + VolumeBackend,
    B::Error: std::fmt::Display + Send + Sync + std::error::Error + 'static,
    R: CommandRunner,
{
    /// Waits for TCP reachability and then authenticated SSH.
    ///
    /// The two waits share one `Bootstrap` observation because they are one
    /// readiness phase: a benchmark records the time the host took to become
    /// usable, not the time a port took to open.
    ///
    /// For example, a host whose port accepts connections before its key is
    /// installed proceeds past the backend wait and then retries authentication
    /// until the readiness policy's deadline.
    pub(super) async fn wait_for_readiness(
        &self,
        handle: &InstanceHandle,
    ) -> Result<InstanceNetworking, RunError<B::Error>> {
        let readiness = self
            .observe_async(
                PhaseKind::Bootstrap,
                bootstrap::wait_for_readiness(
                    BootstrapInputs {
                        backend: &self.backend,
                        syncer: &self.syncer,
                        handle,
                        readiness: self.access_readiness,
                    },
                    self.env.as_ref(),
                ),
            )
            .await;

        readiness.map_err(|stop| match stop.failure {
            BootstrapFailure::Backend(source) => RunError::Wait {
                message: stop.message,
                source,
            },
            BootstrapFailure::BackendTimeout => RunError::BootstrapTimeout {
                message: stop.message,
            },
            BootstrapFailure::Authentication(source) => RunError::SshReadiness {
                message: stop.message,
                source,
            },
        })
    }

    /// Syncs the workspace to `dest`.
    ///
    /// For example, a failed rsync returns the sync error unchanged; the
    /// provisioned scope appends the teardown outcome if teardown also fails.
    pub(super) fn sync(
        &self,
        source: &Utf8Path,
        dest: &SyncDestination,
    ) -> Result<(), RunError<B::Error>> {
        self.observe_sync(PhaseKind::Sync, || {
            self.syncer.sync_with_env(source, dest, self.env.as_ref())
        })
        .map_err(|failure| RunError::Sync {
            message: failure.to_string(),
            source: failure,
        })
    }

    /// Runs `remote_command`.
    ///
    /// A non-zero exit code from the command is a successful result here. For
    /// example, a command exiting 7 returns that status in
    /// [`RemoteCommandOutput`], while a failure to start the command reports
    /// [`RunError::Remote`].
    pub(super) fn run_remote(
        &self,
        networking: &InstanceNetworking,
        remote_command: &str,
    ) -> Result<RemoteCommandOutput, RunError<B::Error>> {
        self.observe_sync(PhaseKind::RemoteExecution, || {
            self.syncer
                .run_remote_with_env(networking, remote_command, self.env.as_ref())
        })
        .map_err(|failure| RunError::Remote {
            message: failure.to_string(),
            source: failure,
        })
    }

    /// Polls for cloud-init's `boot-finished` marker until it appears or the
    /// timeout elapses.
    ///
    /// For example, the marker `/var/lib/cloud/instance/boot-finished`
    /// appearing ends the wait successfully, while the deadline passing reports
    /// [`RunError::ProvisioningTimeout`].
    pub(super) async fn wait_for_cloud_init(
        &self,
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
            Err(CloudInitFailure::Command(source)) => Err(RunError::Provisioning {
                message: source.to_string(),
                source,
            }),
            Err(CloudInitFailure::Timeout) => Err(RunError::ProvisioningTimeout {
                message: format!(
                    "cloud-init did not finish within {} seconds",
                    self.cloud_init_wait_timeout.as_secs()
                ),
            }),
        }
    }

    /// Polls for cloud-init's completion marker.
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
}
