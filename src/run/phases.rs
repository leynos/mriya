//! The individual phases of a run, each reporting its own observation.
//!
//! No helper here cleans anything up: every failure returns to the one
//! top-level exit, which runs the run's ownership-aware cleanup from the
//! ledger. Keeping them together makes that invariant reviewable in one place.

use std::fmt::Display;

use super::{HookCapture, ObservedRun, RunError, RunOrchestrator, StepFailure};
use crate::{
    backend::{Backend, InstanceHandle, InstanceNetworking},
    bench::record::PhaseKind,
    bootstrap::BootstrapFailure,
    cancel::Cancellation,
    sync::{CommandRunner, RemoteCommandOutput, SyncDestination, SyncError, WorkspaceSource},
    volume::VolumeBackend,
};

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
    /// until the readiness policy's deadline.
    pub(super) async fn wait_for_ready(
        &self,
        handle: &InstanceHandle,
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

    /// Syncs the workspace to `dest`.
    ///
    /// For example, a failed rsync returns the sync error; the top-level exit
    /// then cleans the instance up and reports both outcomes together.
    pub(super) fn sync_step(
        &self,
        source: WorkspaceSource<'_>,
        dest: &SyncDestination,
    ) -> Result<(), StepFailure<B::Error>> {
        let synced = self.observe_sync(PhaseKind::Sync, || {
            self.syncer
                .sync_workspace_with_env(source, dest, self.env.as_ref())
        });
        match synced {
            Ok(()) => Ok(()),
            Err(err) => Err(StepFailure::Error(RunError::Sync {
                message: err.to_string(),
                source: err,
            })),
        }
    }

    /// Runs `remote_command`.
    ///
    /// A non-zero exit code from the command is a successful result here.
    ///
    /// For example, a command exiting 7 returns that status in
    /// [`RemoteCommandOutput`], while a failure to start the command returns
    /// the error text.
    pub(super) fn run_remote(
        &self,
        networking: &InstanceNetworking,
        remote_command: &str,
    ) -> Result<RemoteCommandOutput, StepFailure<B::Error>> {
        match self.observe_sync(PhaseKind::RemoteExecution, || {
            self.syncer
                .run_remote_with_env(networking, remote_command, self.env.as_ref())
        }) {
            Ok(result) => Ok(result),
            Err(err) => Err(StepFailure::Error(RunError::Remote {
                message: err.to_string(),
                source: err,
            })),
        }
    }

    /// Runs the remote stage: the optional pre-hook, the workload and the
    /// optional post-hook.
    ///
    /// The stage is split from the phase sequence so collection can run once
    /// after any outcome, including a hook or workload failure, before
    /// teardown. A hook that is not configured is not run at all: there is no
    /// empty command and no extra round trip.
    pub(super) fn run_remote_stage(
        &self,
        phase: &super::flow::PhaseView<'_>,
        cancellation: &Cancellation,
    ) -> Result<ObservedRun, StepFailure<B::Error>> {
        super::support::check_cancelled(cancellation)?;
        let pre = self.run_hook(phase.networking, self.pre_workload_command.as_deref())?;
        super::support::check_cancelled(cancellation)?;
        let output = self.run_remote(phase.networking, phase.remote_command)?;
        // A signal that arrived while the blocking SSH call ran killed the
        // child; the command's own status is then meaningless, and the run is
        // reported as cancelled rather than as a remote failure.
        super::support::check_cancelled(cancellation)?;
        let post = self.run_hook(phase.networking, self.post_workload_command.as_deref())?;
        Ok(ObservedRun {
            output,
            pre_stdout: pre.as_ref().map(|capture| capture.stdout.clone()),
            pre_stdout_truncated: pre.is_some_and(|capture| capture.truncated),
            post_stdout: post.as_ref().map(|capture| capture.stdout.clone()),
            post_stdout_truncated: post.is_some_and(|capture| capture.truncated),
        })
    }

    /// Runs an optional hook command.
    ///
    /// A hook that is not configured is not run at all: there is no empty
    /// command and no extra round trip. A hook that exits non-zero has not
    /// done its job: its output may be a partial probe or no probe at all,
    /// and a benchmark must not record a measurement the hook did not make.
    /// The capture's truncation flag is returned alongside its text so a
    /// consumer that needs the whole output can reject a truncated capture
    /// rather than misread a tail.
    fn run_hook(
        &self,
        networking: &InstanceNetworking,
        hook: Option<&str>,
    ) -> Result<Option<HookCapture>, StepFailure<B::Error>> {
        let Some(command) = hook else {
            return Ok(None);
        };
        match self
            .syncer
            .run_remote_raw_with_env(networking, command, self.env.as_ref())
        {
            Ok(output) if output.exit_code == Some(0) => Ok(Some(HookCapture {
                stdout: output.stdout,
                truncated: output.stdout_truncated,
            })),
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
                Err(StepFailure::Error(RunError::Remote {
                    message: err.to_string(),
                    source: err,
                }))
            }
            Err(err) => Err(StepFailure::Error(RunError::Remote {
                message: err.to_string(),
                source: err,
            })),
        }
    }
}
