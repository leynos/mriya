//! The individual phases of a run, each destroying the instance on failure.
//!
//! Every helper here either completes its phase or tears the instance down and
//! returns the error with the teardown outcome appended. Keeping them together
//! makes that invariant reviewable in one place: no helper may return an error
//! while leaving an instance running.

use std::{fmt::Display, io::Write as _, time::Instant};

use tokio::time::sleep;

use super::{RunError, RunOrchestrator, RunPhase, RunRecorder, RunStop, VolumePhase};
use crate::{
    backend::{Backend, InstanceHandle, InstanceNetworking},
    bench::{observe::Observation, record::PhaseKind},
    run::record::InvocationTiming,
    sync::{CommandRunner, RemoteCommandOutput, SyncError},
    teardown::append_teardown_note,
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

/// What a completed cache mount settled.
enum MountOutcome {
    /// The volume is mounted, including when it already was.
    Mounted,
    /// The mount failed, which a run tolerates.
    BestEffortFailure {
        /// Status reported by the remote mount.
        status: i32,
        /// Trimmed stderr reported by the remote mount.
        stderr: String,
    },
}

/// Why the cache mount did not settle the volume's state.
enum MountFailure {
    /// SSH itself failed, so the remote mount's result is unknown.
    Transport(String),
    /// The mount call could not run.
    Command(SyncError),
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
    /// Waits for the backend to report SSH readiness, destroying the instance
    /// if that fails.
    pub(super) async fn wait_for_ready_or_destroy(
        &self,
        handle: &InstanceHandle,
        request: &crate::backend::InstanceRequest,
        recorder: Option<&mut RunRecorder<'_>>,
    ) -> Result<InstanceNetworking, RunError<B::Error>> {
        let readiness = self
            .observe_async(
                PhaseKind::Bootstrap,
                crate::bootstrap::wait_for_readiness(
                    crate::bootstrap::BootstrapInputs {
                        backend: &self.backend,
                        syncer: &self.syncer,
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
                let message = self
                    .destroy_with_note(
                        handle,
                        request.volume_id.as_deref(),
                        &stop.message,
                        recorder,
                    )
                    .await;
                Err(match stop.failure {
                    crate::bootstrap::BootstrapFailure::Backend(source) => {
                        RunError::Wait { message, source }
                    }
                    crate::bootstrap::BootstrapFailure::BackendTimeout => {
                        RunError::BootstrapTimeout { message }
                    }
                    crate::bootstrap::BootstrapFailure::Authentication(source) => {
                        RunError::SshReadiness { message, source }
                    }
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
        if phase.request.volume_id.is_none() {
            return Ok(());
        }
        self.observer
            .observe(crate::bench::observe::Observation::PhaseStarted(
                PhaseKind::CacheRestore,
            ));
        let started = Instant::now();
        let mounted = self.mount_cache_outcome(phase.networking);
        let duration = started.elapsed();
        match &mounted {
            Ok(MountOutcome::Mounted) => {
                self.observer
                    .observe(crate::bench::observe::Observation::PhaseFinished {
                        phase: PhaseKind::CacheRestore,
                        duration,
                        succeeded: true,
                    });
            }
            Ok(MountOutcome::BestEffortFailure { status, stderr }) => {
                let reason = if stderr.is_empty() {
                    format!("cache mount exited with status {status}")
                } else {
                    format!("cache mount exited with status {status}: {stderr}")
                };
                self.observer
                    .observe(crate::bench::observe::Observation::PhaseUnverified {
                        phase: PhaseKind::CacheRestore,
                        duration,
                        reason: &reason,
                    });
            }
            Err(_) => {
                self.observer
                    .observe(crate::bench::observe::Observation::PhaseFinished {
                        phase: PhaseKind::CacheRestore,
                        duration,
                        succeeded: false,
                    });
            }
        }
        match mounted {
            Ok(_) => Ok(()),
            Err(MountFailure::Command(err)) => {
                let message = self
                    .destroy_with_note(
                        phase.handle,
                        phase.request.volume_id.as_deref(),
                        &err,
                        recorder,
                    )
                    .await;
                Err(RunError::Sync {
                    message,
                    source: err,
                })
            }
            Err(MountFailure::Transport(message)) => {
                let cleaned = self
                    .destroy_with_note(
                        phase.handle,
                        phase.request.volume_id.as_deref(),
                        &message,
                        recorder,
                    )
                    .await;
                Err(RunError::CacheMount { message: cleaned })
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
        phase: &RunPhase<'_>,
        dest: &crate::sync::SyncDestination,
        mut recorder: Option<&mut RunRecorder<'_>>,
    ) -> Result<(), RunError<B::Error>> {
        let synced = self.observe_sync(PhaseKind::Sync, || {
            if phase.sync_exact {
                self.syncer
                    .sync_exact_with_env(phase.source, dest, self.env.as_ref())
            } else {
                self.syncer
                    .sync_with_env(phase.source, dest, self.env.as_ref())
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
                let message = self
                    .destroy_with_note(
                        phase.handle,
                        phase.request.volume_id.as_deref(),
                        &err,
                        recorder,
                    )
                    .await;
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
            self.syncer.run_remote_with_env(
                phase.networking,
                phase.remote_command,
                self.env.as_ref(),
            )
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
                let message = self
                    .destroy_with_note(
                        phase.handle,
                        phase.request.volume_id.as_deref(),
                        &err,
                        recorder,
                    )
                    .await;
                Err(RunError::Remote {
                    message,
                    source: err,
                })
            }
        }
    }

    /// Mounts the cache volume via SSH and classifies the completed call.
    fn mount_cache_outcome(
        &self,
        networking: &InstanceNetworking,
    ) -> Result<MountOutcome, MountFailure> {
        match self.syncer.mount_cache(networking, self.env.as_ref()) {
            Ok(crate::sync::CacheMountOutcome::Mounted) => Ok(MountOutcome::Mounted),
            Ok(crate::sync::CacheMountOutcome::TolerableFailure { status, stderr }) => {
                Ok(MountOutcome::BestEffortFailure { status, stderr })
            }
            Ok(crate::sync::CacheMountOutcome::TransportFailure(failure)) => {
                Err(MountFailure::Transport(failure.to_string()))
            }
            Err(err) => Err(MountFailure::Command(err)),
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
                let message = self
                    .destroy_with_note(
                        phase.handle,
                        phase.request.volume_id.as_deref(),
                        &err,
                        recorder,
                    )
                    .await;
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
                    .destroy_with_note(
                        phase.handle,
                        phase.request.volume_id.as_deref(),
                        &timeout_message,
                        recorder,
                    )
                    .await;
                Err(RunError::ProvisioningTimeout { message })
            }
            Err(CloudInitFailure::Stopped(stop)) => {
                let stop_message = stop.message("during the cloud-init wait");
                let message = self
                    .destroy_with_note(
                        phase.handle,
                        phase.request.volume_id.as_deref(),
                        &stop_message,
                        recorder,
                    )
                    .await;
                Err(stop.into_error(message))
            }
            Err(CloudInitFailure::WrapperFailed) => {
                let reason = crate::run::error::WRAPPER_FAILED_REASON;
                let message = self
                    .destroy_with_note(
                        phase.handle,
                        phase.request.volume_id.as_deref(),
                        &reason,
                        recorder,
                    )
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

    /// Tears down the instance and returns `err` as text, with a note appended
    /// when the detach or teardown also fails.
    ///
    /// The cache volume is detached before the destroy, because deleting an
    /// instance can delete an attached volume. A failed detach retains the
    /// instance and reports that the cache was not confirmed detached.
    ///
    /// For example, a destroy with no cache volume appends
    /// `" (teardown also failed: the instance may still exist)"` when the
    /// provider does not confirm the instance is gone.
    pub(super) async fn destroy_with_note<E: Display>(
        &self,
        handle: &InstanceHandle,
        volume_id: Option<&str>,
        err: &E,
        recorder: Option<&mut RunRecorder<'_>>,
    ) -> String {
        self.observer
            .observe(crate::bench::observe::Observation::PhaseStarted(
                PhaseKind::Teardown,
            ));
        let started = Instant::now();
        let cleanup =
            crate::bootstrap::detach_and_destroy(&self.backend, handle, volume_id, err.to_string())
                .await;
        self.observer
            .observe(crate::bench::observe::Observation::PhaseFinished {
                phase: PhaseKind::Teardown,
                duration: started.elapsed(),
                succeeded: cleanup.confirmed,
            });
        if !cleanup.confirmed {
            drop(writeln!(
                std::io::stderr(),
                "mriya: instance cleanup failed: {message}",
                message = cleanup.message
            ));
        }
        let note = (!cleanup.confirmed).then(|| {
            if cleanup.message.contains("cache detach failed") {
                String::from(
                    " (cache detach failed; detachment could not be confirmed, so the instance was retained)",
                )
            } else {
                String::from(crate::run::error::TEARDOWN_FAILED_NOTE)
            }
        });
        if let Some(active) = recorder {
            active.record_teardown(cleanup.confirmed, note.clone(), self.clock);
        }
        append_teardown_note(err.to_string(), note.as_ref())
    }
}
