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

use super::{ObservedRun, RunError, RunOrchestrator, RunPhase};
use crate::{
    backend::{Backend, InstanceHandle, InstanceRequest},
    bench::{observe::Observation, record::PhaseKind},
    provisioned::{self, TeardownCause},
    sync::CommandRunner,
    volume::VolumeBackend,
};

/// The caller's run inputs, grouped for the provisioned work closure.
struct RunWork<'a> {
    /// The request that created the instance.
    request: &'a InstanceRequest,
    /// The workspace to synchronize.
    source: &'a Utf8Path,
    /// The command to run.
    remote_command: &'a str,
}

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
    /// after the handle exists attempts teardown, exactly as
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
        self.check_ssh_access(&request.project_id).await?;
        let handle = self
            .observe_async(PhaseKind::Allocate, self.backend.create(request))
            .await
            .map_err(RunError::Provision)?;
        self.report_created(&handle, request);

        let volume_id = request.volume_id.clone();
        let work = RunWork {
            request,
            source,
            remote_command,
        };
        let mut teardown =
            async |instance, cause| self.tear_down(instance, cause, volume_id.as_deref()).await;
        provisioned::run_or_destroy(
            handle,
            async |instance: &InstanceHandle| self.run_phases(instance, &work).await,
            &mut teardown,
        )
        .await
        .map_err(|failure| {
            failure.into_error(
                |teardown_failure, error| error.with_teardown_note(teardown_failure),
                |impossible: Infallible, _error| match impossible {},
            )
        })
    }

    /// Refuses before allocation when the configured SSH access route cannot
    /// be confirmed.
    ///
    /// In `project-key` mode the backend is asked for the project's enabled
    /// key state; `ephemeral` and `external` skip that query entirely. A
    /// confirmed empty listing or an unconfirmed state stops the run before
    /// `backend.create`, so no billable instance exists. Local prerequisites
    /// such as a readable identity file are checked by the CLI preparation
    /// before the orchestrator is constructed.
    async fn check_ssh_access(&self, project_id: &str) -> Result<(), RunError<B::Error>> {
        crate::ssh_access::check_project_keys(self.syncer.ssh_access(), || {
            self.backend.project_ssh_key_status(project_id)
        })
        .await
        .map_err(|refusal| RunError::SshAccess {
            error: crate::ssh_access::SshAccessError::Refused(refusal),
        })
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
    /// the gate that makes the connection usable.
    async fn run_phases(
        &self,
        handle: &InstanceHandle,
        work: &RunWork<'_>,
    ) -> Result<ObservedRun, RunError<B::Error>> {
        let networking = self.wait_for_readiness(handle).await?;
        let phase = RunPhase {
            networking: &networking,
            request: work.request,
            source: work.source,
            remote_command: work.remote_command,
        };
        self.prepare_and_run(&phase).await
    }

    /// Applies the teardown policy for the outcome the scope resolved.
    ///
    /// A failure detaches a configured cache volume before destroying the
    /// instance, and retains the instance when the detach cannot be confirmed.
    /// A completed workload destroys the instance without detaching, matching
    /// the behaviour the split lifecycle had.
    async fn tear_down(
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
    /// failed. A failed detach or destroy reports the phase as failed.
    async fn cleanup_after_failure(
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
