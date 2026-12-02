//! The split between an attempt's work and its teardown.
//!
//! A benchmark bounds the work and the teardown by separate deadlines, so it
//! needs both halves as separate steps. The ordinary `execute_observed` path
//! keeps them together.

use camino::Utf8Path;

use super::{ObservedRun, ProvisionedInstance, RunError, RunOrchestrator, RunPhase, StepContext};
use crate::{
    backend::{Backend, InstanceHandle, InstanceRequest},
    bench::record::PhaseKind,
    sync::CommandRunner,
    volume::VolumeBackend,
};

impl<B, R> RunOrchestrator<B, R>
where
    B: Backend + VolumeBackend,
    B::Error: std::fmt::Display + Send + Sync + std::error::Error + 'static,
    R: CommandRunner,
{
    /// Runs every phase up to the post-workload probe and unmounts the cache.
    ///
    /// The instance is not destroyed, so a caller with two separate deadlines
    /// can bound the work and the teardown independently. Any failure before
    /// the return destroys the instance, exactly as [`RunOrchestrator::execute`]
    /// does; a caller that receives a handle owns the teardown.
    ///
    /// A cache whose unmount cannot be verified is flushed and torn down here,
    /// because the caller would otherwise delete the server with unflushed
    /// guest writes.
    ///
    /// # Errors
    ///
    /// Returns [`RunError`] for the same reasons [`RunOrchestrator::execute`]
    /// does.
    pub async fn execute_phases(
        &self,
        request: &InstanceRequest,
        source: &Utf8Path,
        remote_command: &str,
    ) -> Result<(InstanceHandle, ObservedRun), RunError<B::Error>> {
        let handle = self
            .observe_async(PhaseKind::Allocate, self.backend.create(request))
            .await
            .map_err(|error| RunError::Provision(Box::new(error)))?;
        self.report_created(&handle, request);
        let networking = self.wait_for_ready_or_destroy(&handle, request).await?;
        let phase = RunPhase {
            handle: &handle,
            networking: &networking,
            request,
            source,
            remote_command,
        };
        let observed = self.prepare_and_run(&phase).await?;

        if let Some(note) = self.unmount_cache(&networking, request.volume_id.as_deref()) {
            let instance = ProvisionedInstance {
                handle: &handle,
                volume_id: request.volume_id.as_deref(),
            };
            return Err(self.teardown_after_unmount_note(instance, &note).await);
        }

        Ok((handle, observed))
    }

    /// Tears down an instance returned by [`RunOrchestrator::execute_phases`].
    ///
    /// # Errors
    ///
    /// Returns [`RunError::Teardown`] when the provider does not confirm the
    /// instance is gone.
    pub async fn teardown_observed(
        &self,
        handle: InstanceHandle,
        volume_id: Option<&str>,
    ) -> Result<(), RunError<B::Error>> {
        self.destroy_observed(handle, volume_id).await
    }

    /// Builds the step context shared by the post-readiness phases.
    pub(super) fn step_context<'a>(
        handle: &'a InstanceHandle,
        networking: &'a crate::backend::InstanceNetworking,
        request: &'a InstanceRequest,
    ) -> StepContext<'a> {
        StepContext {
            instance: ProvisionedInstance {
                handle,
                volume_id: request.volume_id.as_deref(),
            },
            networking,
        }
    }
}
