//! The provisioned lifetime of a run: allocation, work, and teardown.
//!
//! A benchmark bounds the work and the teardown by separate deadlines, so it
//! needs both halves as separate steps. The ordinary `execute_observed` path
//! keeps them together. A resolved work failure attempts teardown through
//! [`crate::provisioned`]; a successful split execution returns a live handle
//! and transfers teardown responsibility to the caller, who must call
//! [`RunOrchestrator::teardown_observed`].

use std::{convert::Infallible, fmt, time::Instant};

use camino::Utf8Path;

use super::{ObservedRun, RunError, RunInputs, RunOrchestrator, RunPhase, RunRecorder};
use crate::{
    backend::{Backend, InstanceHandle, InstanceRequest},
    bench::{observe::Observation, record::PhaseKind},
    provisioned::{self, TeardownCause},
    sync::CommandRunner,
    volume::VolumeBackend,
};

/// Why one run's teardown did not confirm the instance is gone.
#[derive(Debug)]
pub(super) enum RunTeardownError<BackendError> {
    /// A cache detach failed, so the instance was deliberately retained.
    Retained(String),
    /// The provider did not confirm the instance is gone.
    Destroy(BackendError),
}

impl<BackendError> fmt::Display for RunTeardownError<BackendError>
where
    BackendError: fmt::Display,
{
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Retained(note) => formatter.write_str(note),
            Self::Destroy(source) => write!(formatter, "{source}"),
        }
    }
}

impl<B, R> RunOrchestrator<B, R>
where
    B: Backend + VolumeBackend,
    B::Error: fmt::Display + Send + Sync + std::error::Error + 'static,
    R: CommandRunner,
{
    /// Runs every phase up to the post-workload probe and returns the instance.
    ///
    /// The instance is not destroyed, so a caller with two separate deadlines
    /// can bound the work and the teardown independently. Any resolved failure
    /// after the handle exists attempts teardown exactly as
    /// [`RunOrchestrator::execute`] does; a failed cache detach can retain the
    /// instance with a retention note instead of destroying it, and a caller
    /// that receives a handle owns the teardown.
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
    /// host probe and the workload invocation. Every resolved failure after
    /// allocation is torn down by the provisioned scope, and the teardown
    /// outcome is recorded beside it.
    pub(super) async fn execute_phases_inner(
        &self,
        inputs: &RunInputs<'_>,
        mut recorder: Option<&mut RunRecorder<'_>>,
    ) -> Result<(InstanceHandle, ObservedRun), RunError<B::Error>> {
        if let Some(stop) = self.gate.stop() {
            return Err(stop.into_error(stop.message("before provisioning")));
        }
        if inputs.staged {
            super::destination::validate_recorded_destination::<B::Error>(
                inputs.request,
                self.syncer.config(),
            )?;
        }
        let handle = self
            .observe_async(PhaseKind::Allocate, self.backend.create(inputs.request))
            .await
            .map_err(RunError::Provision)?;
        self.report_created(&handle, inputs.request);
        if let Some(active) = recorder.as_deref_mut() {
            active.record_created(
                &handle,
                |kind| self.backend.volume_type_name(kind),
                self.clock.as_ref(),
            );
        }

        let volume_id = inputs.request.volume_id.clone();
        let mut teardown =
            async |instance, cause| self.tear_down(instance, cause, volume_id.as_deref()).await;
        let result = provisioned::run_or_destroy(
            handle,
            async |instance: &InstanceHandle| {
                self.run_phases(instance, inputs, recorder.as_deref_mut())
                    .await
            },
            &mut teardown,
        )
        .await;

        match result {
            // A wrapper failure or a deadline stop is classified by the
            // caller that records it (`execute_recorded`), which then takes
            // the failed-work cleanup for that outcome. This split-phase path
            // hands the observed run and the live handle to a caller that owns
            // both the classification and the deadline-bounded teardown.
            Ok((live, observed)) => Ok((live, observed)),
            Err(provisioned::ProvisionedFailure::WorkFailed {
                error,
                teardown: teardown_error,
            }) => {
                if let Some(active) = recorder {
                    let note = teardown_error
                        .as_ref()
                        .map(|_| String::from(crate::run::error::TEARDOWN_FAILED_NOTE));
                    active.record_teardown(note.is_none(), note, self.clock.as_ref());
                }
                Err(error.with_teardown_note(teardown_error.as_ref()))
            }
            Err(provisioned::ProvisionedFailure::TeardownFailed {
                completed: impossible,
                ..
            }) => match impossible {},
        }
    }

    /// Tears down an instance returned by [`RunOrchestrator::execute_phases`].
    ///
    /// The teardown is observed as one `Teardown` phase. A failure is reported
    /// without a completed workload, because the caller owns that value.
    ///
    /// # Errors
    ///
    /// Returns [`RunError::Teardown`] when the provider does not confirm the
    /// instance is gone.
    pub async fn teardown_observed(
        &self,
        handle: InstanceHandle,
    ) -> Result<(), RunError<B::Error>> {
        let mut teardown = async |instance, _cause| self.destroy_observed(instance).await;
        provisioned::release(handle, &mut teardown)
            .await
            .map_err(|failure| {
                failure.into_error(
                    |_teardown, impossible: Infallible| match impossible {},
                    |(), source| RunError::Teardown {
                        completed: None,
                        source,
                    },
                )
            })
    }

    /// Runs readiness and every later phase against the borrowed handle.
    ///
    /// Readiness is the first step here so a new phase cannot be added ahead of
    /// the gate that makes the connection usable. The gate is checked after
    /// readiness, so a signal during the wait stops the probe and phases that
    /// follow.
    async fn run_phases(
        &self,
        handle: &InstanceHandle,
        inputs: &RunInputs<'_>,
        mut recorder: Option<&mut RunRecorder<'_>>,
    ) -> Result<ObservedRun, RunError<B::Error>> {
        // A signal that arrived between allocation and readiness must stop the
        // comparison before it waits on a guest that may never be ready.
        if let Some(stop) = self.gate.stop() {
            return Err(stop.into_error(stop.message("after provisioning")));
        }
        let networking = match self.wait_for_readiness(handle, self.gate.deadline()).await {
            Ok(networking) => networking,
            Err(readiness) => {
                // A readiness wait that outlived the declared lifetime is an
                // expiry even though its own diagnostic is a bootstrap error.
                // Checking the gate here keeps the manifest from recording
                // `failed` for a run the operator bounded by a lifetime.
                return Err(self.gate.stop().map_or(readiness, |stop| {
                    stop.into_error(stop.message("during readiness"))
                }));
            }
        };
        // Readiness is a fact the moment the wait succeeds, so it is recorded
        // before a stop check or the probe can delay it.
        if let Some(active) = recorder.as_deref_mut() {
            active.record_ready(self.clock.as_ref());
        }
        if let Some(stop) = self.gate.stop() {
            return Err(stop.into_error(stop.message("after readiness")));
        }
        if let Some(active) = recorder.as_deref_mut() {
            let probe =
                crate::sync::probe_host_with_env(&self.syncer, &networking, self.env.as_ref());
            active.record_host(&probe);
        }
        let phase = RunPhase {
            networking: &networking,
            request: inputs.request,
            source: inputs.source,
            remote_command: inputs.remote_command,
            sync_exact: inputs.staged,
        };
        self.prepare_and_run(&phase, recorder).await
    }

    /// Applies the teardown policy for the outcome the scope resolved.
    ///
    /// A failure detaches a configured cache volume before destroying the
    /// instance, and retains the instance when the detach cannot be confirmed.
    /// A completed workload destroys the instance without detaching, matching
    /// the behaviour the split lifecycle had.
    pub(super) async fn tear_down(
        &self,
        handle: InstanceHandle,
        cause: TeardownCause,
        volume_id: Option<&str>,
    ) -> Result<(), RunTeardownError<B::Error>> {
        match cause {
            TeardownCause::WorkFailed => self.cleanup_after_failure(handle, volume_id).await,
            TeardownCause::WorkSucceeded => self
                .destroy_observed(handle)
                .await
                .map_err(RunTeardownError::Destroy),
        }
    }

    /// Detaches the cache volume, destroys the instance, and reports teardown.
    ///
    /// The teardown is its own observation, separate from the phase that
    /// failed. A failed detach or destroy reports the phase as failed. The
    /// recording execution path calls this for a wrapper stop or failure,
    /// which is failed work even though the phases themselves resolved.
    pub(super) async fn cleanup_after_failure(
        &self,
        handle: InstanceHandle,
        volume_id: Option<&str>,
    ) -> Result<(), RunTeardownError<B::Error>> {
        self.observer
            .observe(Observation::PhaseStarted(PhaseKind::Teardown));
        let started = Instant::now();
        let result = self.detach_and_destroy(handle, volume_id).await;
        self.observer.observe(Observation::PhaseFinished {
            phase: PhaseKind::Teardown,
            duration: started.elapsed(),
            succeeded: result.is_ok(),
        });
        result
    }

    /// Detaches a configured cache volume before destroying the instance.
    ///
    /// A failed detach leaves the instance running, because deleting an
    /// instance can delete an attached volume; the retention note says so.
    async fn detach_and_destroy(
        &self,
        handle: InstanceHandle,
        volume_id: Option<&str>,
    ) -> Result<(), RunTeardownError<B::Error>> {
        if let Some(volume) = volume_id
            && let Err(detach) = self.backend.detach_volume(&handle, volume).await
        {
            let note = crate::bootstrap::detach_failure_note(&detach);
            return Err(RunTeardownError::Retained(note.trim_start().to_owned()));
        }
        self.backend
            .destroy(handle)
            .await
            .map_err(RunTeardownError::Destroy)
    }

    /// Destroys the instance as the final phase.
    ///
    /// Teardown is the phase whose success cannot be assumed: the backend's
    /// `destroy` resolves once the provider has confirmed the resource is
    /// gone, so a resolved call is a verified teardown and a rejected one is
    /// not.
    pub(super) async fn destroy_observed(&self, handle: InstanceHandle) -> Result<(), B::Error> {
        self.observe_async(PhaseKind::Teardown, self.backend.destroy(handle))
            .await
    }
}
