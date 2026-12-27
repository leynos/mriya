//! The individual phases of a run, each reporting its own observation.
//!
//! No helper here cleans anything up: every failure returns to the one
//! top-level exit, which runs the run's ownership-aware cleanup from the
//! ledger. Keeping them together makes that invariant reviewable in one place.

use std::{fmt::Display, time::Instant};

use super::{RunError, RunOrchestrator, RunRecorder, StepFailure};
use crate::{
    backend::{Backend, InstanceHandle, InstanceNetworking},
    bench::record::PhaseKind,
    bootstrap::BootstrapFailure,
    run::record::InvocationTiming,
    sync::{CommandRunner, RemoteCommandOutput, SyncDestination, SyncError, WorkspaceSource},
    volume::VolumeBackend,
};

/// The inputs one workspace-synchronization step takes.
#[derive(Clone, Copy)]
pub(super) struct SyncStep<'source, 'dest> {
    /// The workspace to send.
    pub(super) source: WorkspaceSource<'source>,
    /// Where on the guest the workspace lands.
    pub(super) dest: &'dest SyncDestination,
    /// Whether the transfer must be exact.
    pub(super) exact: bool,
}

impl<B, R> RunOrchestrator<B, R>
where
    B: Backend + VolumeBackend,
    B::Error: Display + Send + Sync + std::error::Error + 'static,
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
                crate::bootstrap::wait_for_readiness(
                    crate::bootstrap::BootstrapInputs {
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

        match readiness {
            Ok(networking) => Ok(networking),
            Err(stop) => Err(match stop.failure {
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
            }),
        }
    }

    /// Syncs the workspace to `dest`, recording the completed transfer.
    ///
    /// A staged tree is sent exactly; an ordinary working tree keeps the
    /// `.gitignore` filter. For example, a failed rsync returns the sync error
    /// unchanged; the provisioned scope appends the teardown outcome if
    /// teardown also fails.
    pub(super) fn sync_step(
        &self,
        step: SyncStep<'_, '_>,
        recorder: Option<&mut RunRecorder<'_>>,
    ) -> Result<(), StepFailure<B::Error>> {
        let SyncStep {
            source,
            dest,
            exact,
        } = step;
        let result = self.observe_sync(PhaseKind::Sync, || {
            if exact {
                self.syncer
                    .sync_exact_with_env(source.as_path(), dest, self.env.as_ref())
            } else {
                self.syncer
                    .sync_workspace_with_env(source, dest, self.env.as_ref())
            }
        });
        match result {
            Ok(()) => {
                if let Some(active) = recorder {
                    active.record_synced(self.clock.as_ref());
                }
                Ok(())
            }
            Err(err) => Err(StepFailure::Error(RunError::Sync {
                message: err.to_string(),
                source: err,
            })),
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
    ) -> Result<RemoteCommandOutput, StepFailure<B::Error>> {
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
        result.map_err(|err| {
            StepFailure::Error(RunError::Remote {
                message: err.to_string(),
                source: err,
            })
        })
    }
}

/// The RFC 3339 timestamps a recorded invocation carries.
struct InvocationTimes<'a> {
    /// When the remote call started.
    started_at: &'a str,
    /// When it finished.
    finished_at: &'a str,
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
        Ok(output) => invocation_status(output.wrapper, output.exit_code),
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
