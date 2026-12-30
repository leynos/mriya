//! Hook execution and cache release helpers for the run orchestrator.

use std::fmt::Display;

use super::{
    RunOrchestrator,
    error::RunWarning,
    types::{HookContext, StepFailure},
};
use crate::{
    backend::{InstanceNetworking, InstanceRequest},
    sync::CommandRunner,
    volume::VolumeBackend,
};

impl<B, R> RunOrchestrator<B, R>
where
    B: crate::backend::Backend + VolumeBackend,
    B::Error: Display + Send + Sync + std::error::Error + 'static,
    R: CommandRunner,
{
    /// Runs an optional hook command.
    ///
    /// A hook that is not configured is not run at all: there is no empty
    /// command and no extra round trip. A hook that exits non-zero has not done
    /// its job: its output may be a partial probe or no probe at all, and a
    /// benchmark must not record a measurement the hook did not make.
    pub(super) fn run_hook(
        &self,
        networking: &InstanceNetworking,
        hook: Option<&str>,
    ) -> Result<Option<String>, StepFailure<B::Error>> {
        let Some(command) = hook else {
            return Ok(None);
        };
        match self.run_hook_raw(networking, command) {
            Ok(output) if output.exit_code == Some(0) => Ok(Some(output.stdout)),
            Ok(output) => Err(StepFailure::Error(self.hook_failure(output))),
            Err(err) => Err(StepFailure::Error(
                self.classify_sync_error(err, HookContext::Remote),
            )),
        }
    }

    /// Releases the cache volume within a shared teardown budget so the guest
    /// stops writing before cleanup.
    ///
    /// Failures are reported as warnings: the volume is detached by cleanup
    /// next, and a failed unmount must not stop that. The release call uses
    /// this orchestrator's injected environment, so a `~/` SSH identity is
    /// expanded exactly as it is for the mount and the workload; reading the
    /// process `HOME` here would let the two disagree.
    pub(super) fn release_cache_until(
        &self,
        request: &InstanceRequest,
        networking: Option<&InstanceNetworking>,
        teardown_deadline: Option<std::time::Instant>,
    ) -> Vec<RunWarning> {
        if request.volume_id.is_none() {
            return Vec::new();
        }
        let Some(ready) = networking else {
            return Vec::new();
        };

        let mount_path = &self.syncer.config().volume_mount_path;
        match self.syncer.release_cache_until(
            &crate::sync::CacheReleaseCall {
                networking: ready,
                teardown_deadline,
                control: self.control.as_ref(),
            },
            self.env.as_ref(),
        ) {
            Ok(()) => Vec::new(),
            Err(error) => vec![RunWarning::CacheRelease {
                mount_path: mount_path.clone(),
                detail: error.to_string(),
            }],
        }
    }
}
