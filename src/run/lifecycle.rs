//! The split between an attempt's work and its teardown.
//!
//! A benchmark bounds the work and the teardown by separate deadlines, so it
//! needs both halves as separate steps. The ordinary `execute_observed` path
//! keeps them together.

use camino::Utf8Path;

use super::{ObservedRun, RunError, RunOrchestrator, RunPhase};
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
    /// Runs every phase up to the post-workload probe and returns the instance.
    ///
    /// The instance is not destroyed, so a caller with two separate deadlines
    /// can bound the work and the teardown independently. Any failure before
    /// the return destroys the instance, exactly as [`RunOrchestrator::execute`]
    /// does; a caller that receives a handle owns the teardown.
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
            .map_err(RunError::Provision)?;
        self.report_created(&handle, request);
        let networking = self
            .wait_for_ready_or_destroy(&handle, request.volume_id.as_deref())
            .await?;
        let phase = RunPhase {
            handle: &handle,
            networking: &networking,
            request,
            source,
            remote_command,
        };
        let observed = self.prepare_and_run(&phase).await?;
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
    ) -> Result<(), RunError<B::Error>> {
        self.destroy_observed(handle).await
    }
}
