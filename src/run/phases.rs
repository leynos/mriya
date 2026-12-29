//! The individual phases of a run, each reporting its own observation.
//!
//! No helper here cleans anything up: every failure returns to the one
//! top-level exit, which runs the run's ownership-aware cleanup from the
//! ledger. Keeping them together makes that invariant reviewable in one place.

use std::fmt::Display;

use super::{HookContext, RunError, RunOrchestrator, StepFailure};
use crate::{
    backend::{Backend, InstanceHandle, InstanceNetworking},
    bench::record::PhaseKind,
    bootstrap::BootstrapFailure,
    sync::{CommandRunner, ControlledCall, RemoteCommandOutput, SyncDestination, WorkspaceSource},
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
                        control: self.control.as_ref(),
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
                BootstrapFailure::Stopped { reason, .. } => RunError::Stopped {
                    reason,
                    message: stop.message,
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
            self.control.as_ref().map_or_else(
                || {
                    self.syncer
                        .sync_workspace_with_env(source, dest, self.env.as_ref())
                },
                |control| {
                    let call = ControlledCall::new(control, self.env.as_ref());
                    self.syncer.sync_controlled(source.as_path(), dest, &call)
                },
            )
        });
        match synced {
            Ok(()) => Ok(()),
            Err(err) => Err(StepFailure::Error(
                self.classify_sync_error(err, HookContext::Sync),
            )),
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
            self.control.as_ref().map_or_else(
                || {
                    self.syncer
                        .run_remote_with_env(networking, remote_command, self.env.as_ref())
                },
                |control| {
                    let call = ControlledCall::new(control, self.env.as_ref());
                    self.syncer
                        .run_remote_controlled(networking, remote_command, &call)
                },
            )
        }) {
            Ok(result) => Ok(result),
            Err(err) => Err(StepFailure::Error(
                self.classify_sync_error(err, HookContext::Remote),
            )),
        }
    }
}
