//! The individual phases of a run, each attempting to tear the instance down on
//! failure.
//!
//! Every helper here either completes its phase or attempts to tear the
//! instance down and returns the error with the teardown outcome appended.
//! Keeping them together makes that flow reviewable in one place: no helper may
//! skip the teardown attempt when returning an error. The attempt is not a
//! guarantee of removal: an unconfirmed cache detach deliberately retains the
//! instance so the cache is not lost.

use std::time::Instant;

use camino::Utf8Path;
use tokio::time::sleep;

use super::{ProvisionedInstance, RunError, RunOrchestrator, RunPhase, StepContext};
use crate::{
    backend::{Backend, InstanceHandle, InstanceNetworking},
    bench::{observe::Observation, record::PhaseKind},
    bootstrap::BootstrapFailure,
    sync::{
        BoundedRemoteCommand,
        CacheProtection,
        CacheRouting,
        CommandRunner,
        RemoteCommandOutput,
        SyncError,
        TransferPolicy,
    },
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
    /// Waits for the backend to report SSH readiness, attempting to tear the
    /// instance down if that fails. The attempt may retain the instance when
    /// cache detachment cannot be confirmed; the readiness error stays the
    /// primary diagnostic.
    pub(super) async fn wait_for_ready_or_destroy(
        &self,
        handle: &InstanceHandle,
        volume_id: Option<&str>,
    ) -> Result<InstanceNetworking, RunError<B::Error>> {
        let instance = ProvisionedInstance { handle, volume_id };
        let readiness = self
            .observe_async(
                PhaseKind::Bootstrap,
                crate::bootstrap::wait_for_readiness(
                    crate::bootstrap::BootstrapInputs {
                        backend: &self.backend,
                        guest: &self.syncer,
                        handle,
                        readiness: self.access_readiness,
                    },
                    self.env.as_ref(),
                ),
            )
            .await;
        match readiness {
            Ok(networking) => Ok(networking),
            Err(stop) => {
                let message = self.teardown_with_note(instance, None, &stop.message).await;
                Err(match stop.failure {
                    BootstrapFailure::Backend(source) => RunError::Wait {
                        message,
                        source: Box::new(source),
                    },
                    BootstrapFailure::BackendTimeout => RunError::BootstrapTimeout { message },
                    BootstrapFailure::Authentication(source) => {
                        RunError::SshReadiness { message, source }
                    }
                })
            }
        }
    }

    /// Runs every phase between readiness and teardown.
    ///
    /// Split from [`RunOrchestrator::execute_observed`] so the sequence reads
    /// as one list of phases and each failure path is named in one place.
    pub(super) async fn prepare_and_run(
        &self,
        phase: &RunPhase<'_>,
    ) -> Result<super::ObservedRun, RunError<B::Error>> {
        let context = Self::step_context(phase.handle, phase.networking, phase.request);
        let cache = self.mount_volume_if_needed(context, phase.request).await?;
        let dest = self.syncer.destination_for(phase.networking);
        self.sync_or_destroy(context, phase.source, &dest).await?;
        if phase.request.cloud_init_user_data.is_some() {
            self.wait_for_cloud_init(context).await?;
        }
        let pre_stdout = self
            .run_hook_or_destroy(context, self.pre_workload_command.as_deref())
            .await?;
        let routing = cache
            .as_ref()
            .map_or(CacheRouting::Unconfigured, |verified| {
                CacheRouting::Required {
                    device: verified.device.clone(),
                }
            });
        let output = self
            .run_remote_or_destroy(context, phase.remote_command, &routing)
            .await?;
        let post_stdout = self
            .run_hook_or_destroy(context, self.post_workload_command.as_deref())
            .await?;
        Ok(super::ObservedRun {
            output,
            pre_stdout,
            post_stdout,
        })
    }

    /// Syncs the workspace to `dest`, attempting to tear the instance down if
    /// that fails. A failed detach can leave the instance in place, and the
    /// sync error stays the primary diagnostic.
    ///
    /// For example, a failed rsync returns the sync error with the teardown
    /// outcome appended, so a leaked instance is never reported as a plain
    /// sync failure.
    pub(super) async fn sync_or_destroy(
        &self,
        context: StepContext<'_>,
        source: &Utf8Path,
        dest: &crate::sync::SyncDestination,
    ) -> Result<(), RunError<B::Error>> {
        // Cache protection applies only where a volume was attached and
        // verified. The generic sync path must leave a project directory below
        // the mount path alone.
        let cache = if context.instance.volume_id.is_some() {
            CacheProtection::Attached
        } else {
            CacheProtection::Unprotected
        };
        let synced = self.observe_sync(PhaseKind::Sync, || {
            self.syncer
                .sync_with_env(source, dest, &TransferPolicy::new(self.env.as_ref(), cache))
        });
        if let Err(err) = synced {
            let message = self
                .teardown_with_note(context.instance, Some(context.networking), &err)
                .await;
            return Err(RunError::Sync {
                message,
                source: err,
            });
        }
        Ok(())
    }

    /// Runs `remote_command`, tearing the instance down only if it could not be
    /// started.
    ///
    /// A non-zero exit code from the command is a successful result here. The
    /// cache routing preamble re-checks the verified device immediately before
    /// the command runs, so a replaced mount fails instead of writing to the
    /// root filesystem.
    ///
    /// For example, a command exiting 7 returns that status in
    /// [`RemoteCommandOutput`], while a failure to start the command attempts
    /// teardown (which can retain the instance if detach is unconfirmed) and
    /// returns the error text.
    pub(super) async fn run_remote_or_destroy(
        &self,
        context: StepContext<'_>,
        remote_command: &str,
        routing: &CacheRouting,
    ) -> Result<RemoteCommandOutput, RunError<B::Error>> {
        match self.observe_sync(PhaseKind::RemoteExecution, || {
            self.syncer.run_remote_with_cache_env(
                context.networking,
                &crate::sync::CachedRemoteCommand {
                    command: remote_command,
                    routing,
                },
                self.env.as_ref(),
            )
        }) {
            Ok(result) => Ok(result),
            Err(err) => {
                let message = self
                    .teardown_with_note(context.instance, Some(context.networking), &err)
                    .await;
                Err(RunError::Remote {
                    message,
                    source: err,
                })
            }
        }
    }

    /// Runs an optional hook command, attempting to tear the instance down if
    /// it cannot run. A failed detach can retain the instance.
    ///
    /// A hook that is not configured is not run at all: there is no empty
    /// command and no extra round trip.
    pub(super) async fn run_hook_or_destroy(
        &self,
        context: StepContext<'_>,
        hook: Option<&str>,
    ) -> Result<Option<String>, RunError<B::Error>> {
        let Some(command) = hook else {
            return Ok(None);
        };
        match self
            .syncer
            .run_remote_raw_with_env(context.networking, command, self.env.as_ref())
        {
            // A hook that exits non-zero has not done its job: its output may
            // be a partial probe or no probe at all, and a benchmark must not
            // record a measurement the hook did not make.
            Ok(output) if output.exit_code == Some(0) => Ok(Some(output.stdout)),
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
                let message = self
                    .teardown_with_note(context.instance, Some(context.networking), &err)
                    .await;
                Err(RunError::Remote {
                    message,
                    source: err,
                })
            }
            Err(err) => {
                let message = self
                    .teardown_with_note(context.instance, Some(context.networking), &err)
                    .await;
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
    /// Each check runs under `timeout` with the remaining budget, so a remote
    /// command that hangs while the SSH session stays responsive cannot
    /// overrun the deadline. A failure to run the check, or a timeout,
    /// attempts teardown; a failed detach can retain the instance. Identity
    /// expansion uses the orchestrator's
    /// injected environment, so polling selects the same SSH identity as
    /// readiness and sync.
    ///
    /// For example, the marker `/var/lib/cloud/instance/boot-finished`
    /// appearing ends the wait successfully, while the deadline passing
    /// attempts teardown and reports the timeout.
    pub(super) async fn wait_for_cloud_init(
        &self,
        context: StepContext<'_>,
    ) -> Result<(), RunError<B::Error>> {
        // Cloud-init readiness is part of bootstrap: it is the guest still
        // becoming usable, and the protocol times it there rather than opening
        // an eighth phase for a wait that only some runs perform. The
        // observation ends before failure cleanup, so teardown is not counted
        // as bootstrap time.
        self.observer
            .observe(Observation::PhaseStarted(PhaseKind::Bootstrap));
        let started = Instant::now();
        let outcome = self.poll_cloud_init(context.networking).await;
        let succeeded = outcome.is_ok();
        self.observer.observe(Observation::PhaseFinished {
            phase: PhaseKind::Bootstrap,
            duration: started.elapsed(),
            succeeded,
        });
        match outcome {
            Ok(()) => Ok(()),
            Err(CloudInitFailure::Command(err)) => {
                let message = self
                    .teardown_with_note(context.instance, Some(context.networking), &err)
                    .await;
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
                let message = self
                    .teardown_with_note(
                        context.instance,
                        Some(context.networking),
                        &timeout_message,
                    )
                    .await;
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
            match self.syncer.run_remote_raw_until_with_env(
                networking,
                &BoundedRemoteCommand {
                    command: &command,
                    deadline,
                },
                self.env.as_ref(),
            ) {
                // A runner is allowed to ignore the deadline it is given. A
                // success observed after the budget expired is therefore not
                // evidence that the guest finished in time, and the workload
                // must not start on it.
                Ok(output) if Self::cloud_init_finished_in_time(&output, deadline) => {
                    return Ok(());
                }
                Ok(output) if output.exit_code == Some(0) => break,
                Ok(_) => {}
                Err(SyncError::DeadlineExceeded { .. }) => break,
                Err(err) => return Err(CloudInitFailure::Command(err)),
            }

            let sleep_budget = deadline.saturating_duration_since(Instant::now());
            if sleep_budget.is_zero() {
                break;
            }
            sleep(self.cloud_init_poll_interval.min(sleep_budget)).await;
        }

        Err(CloudInitFailure::Timeout)
    }

    /// Reports whether `output` is a completion observed within `deadline`.
    ///
    /// A runner may ignore the deadline it is given, so a success that arrives
    /// after the budget expired must not count as completing in time.
    fn cloud_init_finished_in_time(output: &RemoteCommandOutput, deadline: Instant) -> bool {
        output.exit_code == Some(0) && Instant::now() <= deadline
    }
}
