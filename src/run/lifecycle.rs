//! The split between an attempt's work and its teardown.
//!
//! A benchmark bounds the work and the teardown by separate deadlines, so it
//! needs both halves as separate steps. The ordinary `execute_observed` path
//! keeps them together.

use super::{
    ObservedRun,
    RunError,
    RunInputs,
    RunOrchestrator,
    RunPhase,
    RunRecorder,
    phases::TeardownTarget,
};
use crate::{
    backend::{Backend, InstanceHandle},
    bench::record::PhaseKind,
    sync::CommandRunner,
};

impl<B, R> RunOrchestrator<B, R>
where
    B: Backend + crate::volume::VolumeBackend,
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
        request: &crate::backend::InstanceRequest,
        source: &camino::Utf8Path,
        remote_command: &str,
    ) -> Result<(InstanceHandle, ObservedRun), RunError<B::Error>> {
        self.execute_phases_inputs(&RunInputs {
            request,
            source,
            remote_command,
            staged: false,
        })
        .await
    }

    /// Runs the phases from an explicit [`RunInputs`].
    ///
    /// # Errors
    ///
    /// Returns the same failures as [`RunOrchestrator::execute_phases`].
    pub async fn execute_phases_inputs(
        &self,
        inputs: &RunInputs<'_>,
    ) -> Result<(InstanceHandle, ObservedRun), RunError<B::Error>> {
        self.execute_phases_inner(inputs, None).await
    }

    /// Runs the phases while recording the facts each one establishes.
    ///
    /// Ordinary callers pass `None` and make exactly the remote calls they
    /// always did. A recording caller gets the created instance identity, the
    /// host probe and the workload invocation.
    pub(super) async fn execute_phases_inner(
        &self,
        inputs: &RunInputs<'_>,
        mut recorder: Option<&mut RunRecorder<'_>>,
    ) -> Result<(InstanceHandle, ObservedRun), RunError<B::Error>> {
        if let Some(stop) = self.gate.stop() {
            return Err(stop.into_error(stop.message("before provisioning")));
        }
        let handle = self
            .observe_async(PhaseKind::Allocate, self.backend.create(inputs.request))
            .await
            .map_err(RunError::Provision)?;
        self.report_created(&handle, inputs.request);
        if let Some(active) = recorder.as_deref_mut() {
            active.record_created(&handle, |kind| self.backend.volume_type_name(kind));
        }
        if let Some(stop) = self.gate.stop() {
            let message = self
                .destroy_with_note(
                    &TeardownTarget::new(&handle, inputs.request.volume_id.as_deref()),
                    &stop.message("after provisioning"),
                    recorder.as_deref_mut(),
                )
                .await;
            return Err(stop.into_error(message));
        }
        let networking = self
            .wait_for_ready_or_destroy(&handle, inputs.request, recorder.as_deref_mut())
            .await?;
        // Readiness is a fact the moment the wait succeeds, so it is recorded
        // before a stop check or the probe can delay it.
        if let Some(active) = recorder.as_deref_mut() {
            active.record_ready(self.clock);
        }
        // A signal during readiness must not be followed by a host probe.
        if let Some(stop) = self.gate.stop() {
            let message = self
                .destroy_with_note(
                    &TeardownTarget::new(&handle, inputs.request.volume_id.as_deref()),
                    &stop.message("after readiness"),
                    recorder.as_deref_mut(),
                )
                .await;
            return Err(stop.into_error(message));
        }
        if let Some(active) = recorder.as_deref_mut() {
            let probe =
                crate::sync::probe_host_with_env(&self.syncer, &networking, self.env.as_ref());
            active.record_host(&probe);
        }
        let phase = RunPhase {
            handle: &handle,
            networking: &networking,
            request: inputs.request,
            source: inputs.source,
            remote_command: inputs.remote_command,
            sync_exact: inputs.staged,
        };
        let observed = self.prepare_and_run(&phase, recorder).await?;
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
