//! The individual phases of a run, each destroying the instance on failure.
//!
//! Every helper here either completes its phase or tears the instance down and
//! returns the error with the teardown outcome appended. Keeping them together
//! makes that invariant reviewable in one place: no helper may return an error
//! while leaving an instance running.

use std::{fmt::Display, time::Instant};

use shell_escape::unix::escape;
use tokio::time::sleep;

use super::{RunError, RunOrchestrator, RunPhase, RunRecorder, RunStop, VolumePhase};
use crate::{
    backend::{Backend, InstanceHandle, InstanceNetworking},
    bench::{observe::Observation, record::PhaseKind},
    run::record::InvocationTiming,
    sync::{CommandRunner, RemoteCommandOutput, SyncError, create_cache_directories_command},
    teardown::append_teardown_note,
};

/// Returns the workload status and safe failure reason for one wrapper result.
fn invocation_status(
    wrapper: crate::sync::WrapperOutcome,
    exit_code: Option<i32>,
) -> (Option<i32>, Option<String>) {
    match wrapper {
        crate::sync::WrapperOutcome::WorkloadFinished => (exit_code, None),
        crate::sync::WrapperOutcome::DeadlineExceeded => {
            (None, Some(String::from("stopped at the declared lifetime")))
        }
        crate::sync::WrapperOutcome::WrapperFailed => (
            None,
            Some(String::from(crate::run::error::WRAPPER_FAILED_REASON)),
        ),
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
    B: Backend,
    B::Error: std::fmt::Display + Send + Sync + std::error::Error + 'static,
    R: CommandRunner,
{
    /// Waits for the backend to report SSH readiness, destroying the instance
    /// if that fails.
    pub(super) async fn wait_for_ready_or_destroy(
        &self,
        handle: &InstanceHandle,
        recorder: Option<&mut RunRecorder<'_>>,
    ) -> Result<InstanceNetworking, RunError<B::Error>> {
        match self
            .observe_async(PhaseKind::Bootstrap, self.backend.wait_for_ready(handle))
            .await
        {
            Ok(net) => Ok(net),
            Err(err) => {
                let message = self.destroy_with_note(handle, &err, recorder).await;
                Err(RunError::Wait {
                    message,
                    source: err,
                })
            }
        }
    }

    /// Mounts the cache volume only when the request attached one.
    ///
    /// For example, a request carrying a `volume_id` mounts it, while one
    /// without an attached volume returns `Ok(())` without contacting the
    /// instance at all.
    pub(super) async fn mount_volume_if_needed(
        &self,
        phase: &VolumePhase<'_>,
        recorder: Option<&mut RunRecorder<'_>>,
    ) -> Result<(), RunError<B::Error>> {
        if phase.request.volume_id.is_some() {
            // The observation ends before failure cleanup starts, so teardown
            // is not attributed to the cache-restore phase.
            let mounted = self.observe_sync(PhaseKind::CacheRestore, || {
                self.mount_cache(phase.networking)
            });
            if let Err(err) = mounted {
                let message = self.destroy_with_note(phase.handle, &err, recorder).await;
                return Err(RunError::Sync {
                    message,
                    source: err,
                });
            }
        }
        Ok(())
    }

    /// Syncs the workspace to `dest`, destroying the instance if that fails.
    ///
    /// For example, a failed rsync returns the sync error with the teardown
    /// outcome appended, so a leaked instance is never reported as a plain
    /// sync failure.
    pub(super) async fn sync_or_destroy(
        &self,
        phase: &RunPhase<'_>,
        dest: &crate::sync::SyncDestination,
        mut recorder: Option<&mut RunRecorder<'_>>,
    ) -> Result<(), RunError<B::Error>> {
        let synced = self.observe_sync(PhaseKind::Sync, || {
            if phase.sync_exact {
                self.syncer.sync_exact(phase.source, dest)
            } else {
                self.syncer.sync(phase.source, dest)
            }
        });
        match synced {
            Ok(()) => {
                if let Some(active) = recorder.as_deref_mut() {
                    active.record_synced(self.clock);
                }
                Ok(())
            }
            Err(err) => {
                let message = self.destroy_with_note(phase.handle, &err, recorder).await;
                Err(RunError::Sync {
                    message,
                    source: err,
                })
            }
        }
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
        phase: &RunPhase<'_>,
        mut recorder: Option<&mut RunRecorder<'_>>,
    ) -> Result<RemoteCommandOutput, RunError<B::Error>> {
        let started_at = self.clock.now_rfc3339();
        let result = self.observe_sync(PhaseKind::RemoteExecution, || {
            self.syncer
                .run_remote(phase.networking, phase.remote_command)
        });
        let finished_at = self.clock.now_rfc3339();
        match result {
            Ok(output) => {
                if let Some(active) = recorder.as_deref_mut() {
                    // A wrapper sentinel is not a status the workload
                    // reported, so it is recorded as a reason instead.
                    let (exit_code, error) = invocation_status(output.wrapper, output.exit_code);
                    let invocation = active.single_invocation(InvocationTiming {
                        started_at,
                        finished_at,
                        exit_code,
                        error,
                    });
                    active.record_invocation(invocation);
                }
                Ok(output)
            }
            Err(err) => {
                if let Some(active) = recorder.as_deref_mut() {
                    let invocation = active.single_invocation(InvocationTiming {
                        started_at,
                        finished_at,
                        exit_code: None,
                        error: Some(crate::run::error::sync_problem(&err)),
                    });
                    active.record_invocation(invocation);
                }
                let message = self.destroy_with_note(phase.handle, &err, recorder).await;
                Err(RunError::Remote {
                    message,
                    source: err,
                })
            }
        }
    }

    /// Mounts the cache volume via SSH and creates cache subdirectories.
    ///
    /// The mount command is idempotent: it creates the mount point directory
    /// and attempts to mount `/dev/vdb`. The mount itself is best-effort
    /// because the command uses `|| true` for graceful degradation. Only SSH
    /// execution failures are surfaced as errors.
    ///
    /// When `create_cache_directories` is enabled in the sync configuration,
    /// the cache subdirectories are created after mounting so that language
    /// toolchains can write immediately.
    ///
    /// For example, with cache directories enabled and the path already a
    /// mount point, `/mnt/mriya-cache/npm` and its siblings are created before
    /// the remote command runs, so a toolchain usually does not have to create
    /// them itself.
    ///
    /// Creation is only *attempted*, never guaranteed. The guard
    /// `mountpoint -q` tests whether the path *is* a mount point rather than
    /// whether this mount attempt succeeded, so an earlier mount can satisfy
    /// it; when the path is not a mount point at all, nothing is attempted.
    /// The creation command itself ends in `2>/dev/null || true`, so a
    /// read-only or full filesystem also leaves no directories without failing
    /// the run. A toolchain must therefore cope with their absence.
    fn mount_cache(&self, networking: &InstanceNetworking) -> Result<(), SyncError> {
        let config = self.syncer.config();
        let mount_path = &config.volume_mount_path;
        let escaped_mount_path = escape(mount_path.as_str().into());

        let mkdir_cache_dirs = if config.create_cache_directories {
            format!(
                " && if mountpoint -q {path} 2>/dev/null; then {create_dirs}; fi",
                path = escaped_mount_path,
                create_dirs = create_cache_directories_command(mount_path)
            )
        } else {
            String::new()
        };

        let mount_command = format!(
            concat!(
                "sudo mkdir -p {path} && ",
                "sudo mount /dev/vdb {path} 2>/dev/null || true"
            ),
            path = escaped_mount_path
        );

        let full_command = format!("{mount_command}{mkdir_cache_dirs}");

        self.syncer
            .run_remote_raw(networking, &full_command)
            .map(|_| ())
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
            Err(CloudInitFailure::Command(err)) => {
                let stopped_at_deadline = matches!(&err, SyncError::DeadlineExceeded { .. });
                let message = self.destroy_with_note(phase.handle, &err, recorder).await;
                if stopped_at_deadline {
                    Err(RunStop::Expired.into_error(message))
                } else {
                    Err(RunError::Provisioning {
                        message,
                        source: err,
                    })
                }
            }
            Err(CloudInitFailure::Timeout) => {
                let timeout_message = format!(
                    "cloud-init did not finish within {} seconds",
                    self.cloud_init_wait_timeout.as_secs()
                );
                let message = self
                    .destroy_with_note(phase.handle, &timeout_message, recorder)
                    .await;
                Err(RunError::ProvisioningTimeout { message })
            }
            Err(CloudInitFailure::Stopped(stop)) => {
                let stop_message = stop.message("during the cloud-init wait");
                let message = self
                    .destroy_with_note(phase.handle, &stop_message, recorder)
                    .await;
                Err(stop.into_error(message))
            }
            Err(CloudInitFailure::WrapperFailed) => {
                let reason = crate::run::error::WRAPPER_FAILED_REASON;
                let message = self
                    .destroy_with_note(phase.handle, &reason, recorder)
                    .await;
                Err(RunError::WrapperFailed { message })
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
            let finished = match self.syncer.run_remote(networking, &command) {
                Ok(output) => match output.wrapper {
                    // The guest stopped the probe at the lifetime; polling
                    // again would only repeat the same stop.
                    crate::sync::WrapperOutcome::DeadlineExceeded => {
                        return Err(CloudInitFailure::Stopped(RunStop::Expired));
                    }
                    crate::sync::WrapperOutcome::WrapperFailed => {
                        return Err(CloudInitFailure::WrapperFailed);
                    }
                    crate::sync::WrapperOutcome::WorkloadFinished => {
                        matches!(output.exit_code, Some(0))
                    }
                },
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
        recorder: Option<&mut RunRecorder<'_>>,
    ) -> String {
        // Cleanup after a failure is still teardown work, so the observer sees
        // its cost on every path rather than only on a clean run.
        let teardown_error = self
            .observe_async(PhaseKind::Teardown, self.backend.destroy(handle.clone()))
            .await
            .err();
        // Provider text can quote a request or a response and must not reach
        // the manifest, so it is reported on stderr and the manifest carries
        // only a fixed note that the resource may remain.
        if let Some(failure) = &teardown_error {
            use std::io::Write as _;
            drop(writeln!(
                std::io::stderr(),
                "mriya: instance teardown failed: {failure}"
            ));
        }
        let note = teardown_error
            .as_ref()
            .map(|_| String::from(crate::run::error::TEARDOWN_FAILED_NOTE));
        if let Some(active) = recorder {
            active.record_teardown(teardown_error.is_none(), note.clone(), self.clock);
        }
        append_teardown_note(err.to_string(), note.as_ref())
    }
}
