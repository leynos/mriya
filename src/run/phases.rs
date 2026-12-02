//! The individual phases of a run, each tearing the instance down on failure.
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

use super::{ProvisionedInstance, RunError, RunOrchestrator, RunPhase, StepContext};
use crate::{
    backend::{Backend, InstanceHandle, InstanceNetworking},
    bench::{observe::Observation, record::PhaseKind},
    sync::{CacheRouting, CommandRunner, RemoteCommandOutput, SyncError},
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

/// Formats a remaining duration as GNU `timeout` seconds, truncated to
/// milliseconds so the bound never exceeds the deadline.
fn format_timeout_budget(remaining: Duration) -> String {
    let seconds = remaining.as_secs();
    let millis = remaining.subsec_millis();
    if seconds == 0 && millis == 0 {
        // Sub-millisecond budgets keep their precision in microseconds; a
        // zero budget is handled before the probe is launched.
        return format!("0.{:06}", remaining.subsec_micros());
    }
    format!("{seconds}.{millis:03}")
}

impl<B, R> RunOrchestrator<B, R>
where
    B: Backend + VolumeBackend,
    B::Error: std::fmt::Display + Send + Sync + std::error::Error + 'static,
    R: CommandRunner,
{
    /// Waits for the backend to report SSH readiness, destroying the instance
    /// if that fails.
    pub(super) async fn wait_for_ready_or_destroy(
        &self,
        handle: &InstanceHandle,
        request: &crate::backend::InstanceRequest,
    ) -> Result<InstanceNetworking, RunError<B::Error>> {
        let instance = ProvisionedInstance {
            handle,
            volume_id: request.volume_id.as_deref(),
        };
        match self
            .observe_async(PhaseKind::Bootstrap, self.backend.wait_for_ready(handle))
            .await
        {
            Ok(net) => Ok(net),
            Err(err) => {
                let message = self.teardown_with_note(instance, None, &err).await;
                Err(RunError::Wait {
                    message,
                    source: Box::new(err),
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

    /// Syncs the workspace to `dest`, destroying the instance if that fails.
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
        let synced = self.observe_sync(PhaseKind::Sync, || self.syncer.sync(source, dest));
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
    /// [`RemoteCommandOutput`], while a failure to start the command destroys
    /// the instance and returns the error text.
    pub(super) async fn run_remote_or_destroy(
        &self,
        context: StepContext<'_>,
        remote_command: &str,
        routing: &CacheRouting,
    ) -> Result<RemoteCommandOutput, RunError<B::Error>> {
        match self.observe_sync(PhaseKind::RemoteExecution, || {
            self.syncer
                .run_remote_with_cache(context.networking, remote_command, routing)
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

    /// Runs an optional hook command, destroying the instance if it cannot run.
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
        match self.syncer.run_remote_raw(context.networking, command) {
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
    /// destroys the instance.
    ///
    /// For example, the marker `/var/lib/cloud/instance/boot-finished`
    /// appearing ends the wait successfully, while the deadline passing
    /// destroys the instance and reports the timeout.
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

        while Instant::now() <= deadline {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.as_micros() == 0 {
                break;
            }
            // Keep the fractional remainder, truncated to milliseconds so it
            // cannot exceed the deadline the outer SSH timeout enforces.
            let budget_seconds = format_timeout_budget(remaining);
            let command =
                format!("timeout {budget_seconds} sudo test -f {cloud_init_finished_marker}");
            let finished = match self
                .syncer
                .run_remote_with_timeout(networking, &command, remaining)
            {
                Ok(output) => matches!(output.exit_code, Some(0)),
                Err(err) => return Err(CloudInitFailure::Command(err)),
            };

            if finished {
                return Ok(());
            }

            let sleep_budget = deadline.saturating_duration_since(Instant::now());
            if sleep_budget.is_zero() {
                break;
            }
            sleep(self.cloud_init_poll_interval.min(sleep_budget)).await;
        }

        Err(CloudInitFailure::Timeout)
    }

    /// Tears the instance down and returns `err` as text, with a note appended
    /// when the teardown also fails.
    ///
    /// A configured cache is flushed and unmounted first when the instance is
    /// reachable; teardown then stops the server, detaches the volume, waits
    /// for it to become `available`, and only then deletes the server.
    ///
    /// For example, `teardown` failing yields `"<err> (teardown also failed:
    /// ...)"` rather than discarding the original error.
    pub(super) async fn teardown_with_note<E: Display>(
        &self,
        instance: ProvisionedInstance<'_>,
        networking: Option<&InstanceNetworking>,
        err: &E,
    ) -> String {
        let mut message = err.to_string();
        if let Some(reachable) = networking
            && let Some(note) = self.unmount_cache(reachable, instance.volume_id)
        {
            message = format!("{message} ({note})");
        }
        self.finish_teardown(instance, message).await
    }

    /// Tears the instance down after an unmount failure and returns the typed
    /// error.
    pub(super) async fn teardown_after_unmount_note(
        &self,
        instance: ProvisionedInstance<'_>,
        note: &str,
    ) -> RunError<B::Error> {
        let message = self.finish_teardown(instance, note.to_owned()).await;
        RunError::Unmount { message }
    }

    /// Performs the teardown and appends its outcome to `message`.
    async fn finish_teardown(&self, instance: ProvisionedInstance<'_>, message: String) -> String {
        // Cleanup after a failure is still teardown work, so the observer sees
        // its cost on every path rather than only on a clean run.
        let teardown_error = self
            .observe_async(
                PhaseKind::Teardown,
                self.backend.teardown(instance.handle, instance.volume_id),
            )
            .await
            .err();
        match teardown_error {
            Some(failure) => append_teardown_note(message, Some(&failure.source)),
            None => message,
        }
    }
}
