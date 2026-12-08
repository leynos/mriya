//! The individual phases of a run, each destroying the instance on failure.
//!
//! Every helper either completes its phase or tears the instance down and
//! returns the error with the teardown outcome appended, so no helper may
//! return an error while leaving an instance running. Mounting, cloud-init
//! waiting and teardown live in submodules; the readiness, sync and remote
//! phases stay here.

use super::{RunError, RunOrchestrator, RunPhase, RunRecorder, VolumePhase};
use crate::{
    backend::{Backend, InstanceHandle, InstanceNetworking},
    bench::record::PhaseKind,
    run::record::InvocationTiming,
    sync::{CommandRunner, RemoteCommandOutput},
};

/// The instance resources a teardown must dispose of.
#[derive(Clone, Copy)]
pub(super) struct TeardownTarget<'a> {
    /// The instance to destroy.
    pub(super) handle: &'a InstanceHandle,
    /// The attached cache volume to detach first, when there is one.
    pub(super) volume_id: Option<&'a str>,
}

impl<'a> TeardownTarget<'a> {
    /// Names the instance and the cache volume attached to it, if any.
    #[must_use]
    pub(super) const fn new(handle: &'a InstanceHandle, volume_id: Option<&'a str>) -> Self {
        Self { handle, volume_id }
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

mod cloud_init;
mod mount;
mod teardown;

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
                        &TeardownTarget::new(handle, request.volume_id.as_deref()),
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
                        &TeardownTarget::new(phase.handle, phase.request.volume_id.as_deref()),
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
                        &TeardownTarget::new(phase.handle, phase.request.volume_id.as_deref()),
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
}
