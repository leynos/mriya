//! The individual phases of a run.
//!
//! Every helper here reports its own failure and returns it. None of them
//! destroys the instance: a resolved error leaves the work closure, and the
//! provisioned scope runs teardown once for every outcome. Keeping that rule
//! here makes it visible that no phase can skip or duplicate cleanup.

use std::time::Instant;

use camino::Utf8Path;

use super::{RunError, RunOrchestrator, RunRecorder, RunStop};
use crate::{
    backend::{Backend, InstanceHandle, InstanceNetworking},
    bench::{observe::Observation, record::PhaseKind},
    bootstrap::{self, BootstrapFailure, BootstrapInputs},
    run::record::InvocationTiming,
    sync::{CommandRunner, RemoteCommandOutput, SyncDestination, SyncError},
    volume::VolumeBackend,
};

/// One workspace transfer's destination and exactness.
#[derive(Clone, Copy)]
pub(super) struct SyncTarget<'a> {
    /// Where the transfer lands.
    pub(super) destination: &'a SyncDestination,
    /// Whether the staged tree must be sent exactly.
    pub(super) exact: bool,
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
        // The local runner stopped the probe at the shared deadline before any
        // wrapper result arrived. That is an expiry, not a provisioning
        // failure; other runner errors stay provisioning failures.
        Err(SyncError::DeadlineExceeded { .. }) => Err(CloudInitFailure::Stopped(RunStop::Expired)),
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
    /// until the readiness policy's deadline. When `deadline` is supplied, the
    /// whole readiness wait is capped at the time left before it, so a run
    /// with a shorter declared lifetime reaches teardown at that lifetime
    /// rather than after the bootstrap budget.
    pub(super) async fn wait_for_readiness(
        &self,
        handle: &InstanceHandle,
        deadline: Option<Instant>,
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
                        deadline,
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

    /// Syncs the workspace to `dest`, recording the completed transfer.
    ///
    /// A staged tree is sent exactly; an ordinary working tree keeps the
    /// `.gitignore` filter. For example, a failed rsync returns the sync error
    /// unchanged; the provisioned scope appends the teardown outcome if
    /// teardown also fails.
    pub(super) fn sync(
        &self,
        source: &Utf8Path,
        target: SyncTarget<'_>,
        recorder: Option<&mut RunRecorder<'_>>,
    ) -> Result<(), RunError<B::Error>> {
        let dest = target.destination;
        let result = self.observe_sync(PhaseKind::Sync, || {
            if target.exact {
                self.syncer
                    .sync_exact_with_env(source, dest, self.env.as_ref())
            } else {
                self.syncer.sync_with_env(source, dest, self.env.as_ref())
            }
        });
        match result {
            Ok(()) => {
                if let Some(active) = recorder {
                    active.record_synced(self.clock.as_ref());
                }
                Ok(())
            }
            Err(failure) => Err(RunError::Sync {
                message: failure.to_string(),
                source: failure,
            }),
        }
    }

    /// Runs `remote_command`, recording the invocation.
    ///
    /// A non-zero exit code from the command is a successful result here. For
    /// example, a command exiting 7 returns that status in
    /// [`RemoteCommandOutput`], while a failure to start the command reports
    /// [`RunError::Remote`]. A wrapper stop or failure is returned in the
    /// output for the caller to classify.
    pub(super) fn run_remote(
        &self,
        networking: &InstanceNetworking,
        remote_command: &str,
        recorder: Option<&mut RunRecorder<'_>>,
    ) -> Result<RemoteCommandOutput, RunError<B::Error>> {
        let started_at = self.clock.as_ref().now_rfc3339();
        let result = self.observe_sync(PhaseKind::RemoteExecution, || {
            self.syncer
                .run_remote_with_env(networking, remote_command, self.env.as_ref())
        });
        let finished_at = self.clock.as_ref().now_rfc3339();
        record_remote_invocation(
            &InvocationTimes {
                started_at: &started_at,
                finished_at: &finished_at,
            },
            &result,
            recorder,
        );
        result.map_err(|err| RunError::Remote {
            message: err.to_string(),
            source: err,
        })
    }

    /// Polls for cloud-init's `boot-finished` marker until it appears or the
    /// timeout elapses.
    ///
    /// A gate stop or wrapper failure during the wait returns its own error so
    /// the run is not reported as a provisioning failure. For example, the
    /// marker `/var/lib/cloud/instance/boot-finished` appearing ends the wait
    /// successfully, while the deadline passing reports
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
            Err(CloudInitFailure::Stopped(stop)) => {
                Err(stop.into_error(stop.message("during the cloud-init wait")))
            }
            Err(CloudInitFailure::WrapperFailed) => Err(RunError::WrapperFailed {
                message: String::from(crate::run::error::WRAPPER_FAILED_REASON),
            }),
        }
    }

    /// Polls for cloud-init's completion marker.
    ///
    /// Split from [`RunOrchestrator::wait_for_cloud_init`] so the observation
    /// ends before failure cleanup begins and teardown gets its own span. The
    /// deadline and sleep use Tokio's clock, so a test on a paused runtime can
    /// drive the timeout without waiting in real time, while a probe that
    /// succeeds at the last moment is still accepted because the timeout is
    /// checked only after a failed probe.
    async fn poll_cloud_init(
        &self,
        networking: &InstanceNetworking,
    ) -> Result<(), CloudInitFailure> {
        let deadline = tokio::time::Instant::now() + self.cloud_init_wait_timeout;
        let cloud_init_finished_marker = "/var/lib/cloud/instance/boot-finished";
        let command = format!("sudo test -f {cloud_init_finished_marker}");

        loop {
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
            if tokio::time::Instant::now() >= deadline {
                return Err(CloudInitFailure::Timeout);
            }

            tokio::time::sleep(self.cloud_init_poll_interval).await;
        }
    }
}

/// The RFC 3339 timestamps a recorded invocation carries.
struct InvocationTimes<'a> {
    /// When the remote call started.
    started_at: &'a str,
    /// When it finished.
    finished_at: &'a str,
}

/// Records one remote invocation, success or failure, for the manifest.
///
/// A wrapper sentinel is not a status the workload reported, so it is recorded
/// as a reason instead of an exit code.
fn record_remote_invocation(
    times: &InvocationTimes<'_>,
    result: &Result<RemoteCommandOutput, SyncError>,
    recorder: Option<&mut RunRecorder<'_>>,
) {
    let Some(active) = recorder else {
        return;
    };
    let (exit_code, error) = match result {
        Ok(output) => {
            let (exit_code, error) = invocation_status(output.wrapper, output.exit_code);
            (exit_code, error)
        }
        Err(err) => (None, Some(crate::run::error::sync_problem(err))),
    };
    let invocation = active.single_invocation(InvocationTiming {
        started_at: times.started_at.to_owned(),
        finished_at: times.finished_at.to_owned(),
        exit_code,
        error,
    });
    active.record_invocation(invocation);
}
