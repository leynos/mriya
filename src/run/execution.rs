//! Run execution: the workflow, observation and recorded outcome.
//!
//! These methods drive the phases and teardown; the builder and accessors stay
//! in the parent module so the orchestrator's construction reads in one place.

use std::fmt::Display;

use camino::Utf8Path;

use super::{ObservedRun, RunError, RunInputs, RunOrchestrator, RunRecorder, RunStop};
use crate::{
    backend::{Backend, InstanceHandle},
    provenance::RunStatus,
    sync::{CommandRunner, RemoteCommandOutput, WrapperOutcome},
};

/// The instance and wrapper result a failed wrapper stop tears down.
///
/// Grouped so [`RunOrchestrator::fail_wrapper_work`] states the instance, the
/// wrapper outcome and the cache volume in one value.
struct WrapperStop<'a> {
    /// Instance to tear down.
    handle: InstanceHandle,
    /// What the guest wrapper reported.
    wrapper: WrapperOutcome,
    /// Cache volume attached to the request, when it configured one.
    volume_id: Option<&'a str>,
}

impl<B, R> RunOrchestrator<B, R>
where
    B: Backend + crate::volume::VolumeBackend,
    B::Error: Display + Send + Sync + std::error::Error + 'static,
    R: CommandRunner,
{
    /// Runs the end-to-end workflow and returns the remote command output.
    ///
    /// The remote exit code is returned even when non-zero. Teardown is
    /// always attempted; when teardown fails the error is surfaced even if
    /// the remote command succeeded.
    ///
    /// # Errors
    ///
    /// Returns [`RunError`] when provisioning, readiness checks,
    /// synchronization, remote execution, or teardown fail.
    pub async fn execute(
        &self,
        request: &crate::backend::InstanceRequest,
        source: &Utf8Path,
        remote_command: &str,
    ) -> Result<RemoteCommandOutput, RunError<B::Error>> {
        self.execute_inputs(&unstaged_inputs(request, source, remote_command))
            .await
    }

    /// Runs the workflow from an explicit [`RunInputs`].
    ///
    /// # Errors
    ///
    /// Returns the same failures as [`RunOrchestrator::execute`].
    pub async fn execute_inputs(
        &self,
        inputs: &RunInputs<'_>,
    ) -> Result<RemoteCommandOutput, RunError<B::Error>> {
        let observed = self.execute_observed_inputs(inputs).await?;
        match observed.output.wrapper {
            crate::sync::WrapperOutcome::DeadlineExceeded => {
                let stop = self.gate.stop().unwrap_or(RunStop::Expired);
                return Err(stop.into_error(stop.message("during the workload")));
            }
            crate::sync::WrapperOutcome::WrapperFailed => {
                return Err(RunError::WrapperFailed {
                    message: String::from(crate::run::error::WRAPPER_FAILED_REASON),
                });
            }
            crate::sync::WrapperOutcome::WorkloadFinished => {}
        }
        Ok(observed.output)
    }

    /// Runs the workflow and returns the workload output with the two optional
    /// probe outputs.
    ///
    /// With neither hook configured this performs exactly the calls
    /// [`RunOrchestrator::execute`] performs and makes no extra remote calls,
    /// so an ordinary run is unchanged. A benchmark sets both hooks and reads
    /// the guest facts they report.
    ///
    /// # Errors
    ///
    /// Returns [`RunError`] for the same reasons [`RunOrchestrator::execute`]
    /// does. A hook that fails is reported as a remote failure, because a
    /// benchmark that could not measure the guest has not measured the run.
    pub async fn execute_observed(
        &self,
        request: &crate::backend::InstanceRequest,
        source: &Utf8Path,
        remote_command: &str,
    ) -> Result<ObservedRun, RunError<B::Error>> {
        self.execute_observed_inputs(&unstaged_inputs(request, source, remote_command))
            .await
    }

    /// Runs the workflow from an explicit [`RunInputs`].
    ///
    /// # Errors
    ///
    /// Returns the same failures as [`RunOrchestrator::execute_observed`].
    pub async fn execute_observed_inputs(
        &self,
        inputs: &RunInputs<'_>,
    ) -> Result<ObservedRun, RunError<B::Error>> {
        self.execute_inner(inputs, None).await
    }

    /// Runs the workflow while recording its facts into `recorder`.
    ///
    /// The record is populated as each fact becomes known, and the final
    /// outcome is written on both success and failure. The orchestrator does
    /// not persist the manifest: the caller owns the path and writes it after
    /// this returns, so a filesystem failure cannot change the run's result.
    ///
    /// # Errors
    ///
    /// Returns [`RunError`] for the same reasons
    /// [`RunOrchestrator::execute`] does.
    pub async fn execute_recorded(
        &self,
        inputs: &RunInputs<'_>,
        recorder: &mut RunRecorder<'_>,
    ) -> Result<RemoteCommandOutput, RunError<B::Error>> {
        let cache = self
            .syncer
            .config()
            .cache_settings(inputs.request.volume_id.clone());
        recorder.record_request(inputs.request, &cache, |kind| {
            self.backend.volume_type_name(kind)
        });
        if let Some(stop) = self.gate.stop() {
            let message = stop.message("before provisioning");
            recorder.finish(
                crate::provenance::OutcomeRecord::new(stop.status(), None, Some(message.clone())),
                self.clock.as_ref(),
            );
            return Err(stop.into_error(message));
        }
        match self.execute_inner(inputs, Some(&mut *recorder)).await {
            Ok(observed) => {
                // `execute_inner` has already classified the wrapper: a
                // deadline stop or wrapper failure returns there as failed
                // work, so only a genuine workload result reaches this arm.
                let exit_code = observed.output.exit_code;
                let status = if exit_code == Some(0) {
                    RunStatus::Completed
                } else {
                    RunStatus::CommandFailed
                };
                recorder.finish(
                    crate::provenance::OutcomeRecord::new(status, exit_code, None),
                    self.clock.as_ref(),
                );
                Ok(observed.output)
            }
            Err(err) => {
                let status = err.status();
                recorder.finish(
                    crate::provenance::OutcomeRecord::new(
                        status,
                        err.exit_code(),
                        Some(err.manifest_message()),
                    ),
                    self.clock.as_ref(),
                );
                Err(err)
            }
        }
    }

    /// Runs the phases and tears down, optionally recording both halves.
    async fn execute_inner(
        &self,
        inputs: &RunInputs<'_>,
        mut recorder: Option<&mut RunRecorder<'_>>,
    ) -> Result<ObservedRun, RunError<B::Error>> {
        let (handle, observed) = self
            .execute_phases_inner(inputs, recorder.as_deref_mut())
            .await?;
        // A wrapper failure or a deadline stop is failed work, not a completed
        // workload whose sentinel is a status: it takes the failed-work
        // cleanup, which detaches a configured cache, rather than the plain
        // destroy. A genuine workload exit keeps the completed-work teardown.
        if observed.output.wrapper != crate::sync::WrapperOutcome::WorkloadFinished {
            let stop = WrapperStop {
                handle,
                wrapper: observed.output.wrapper,
                volume_id: inputs.request.volume_id.as_deref(),
            };
            return Err(self.fail_wrapper_work(stop, recorder).await);
        }
        self.finish_observed(handle, observed, recorder).await
    }

    /// Tears down after a wrapper failure or deadline stop and reports it.
    ///
    /// Kept out of [`RunOrchestrator::execute_inner`] so the ordinary
    /// completed-work teardown reads as one path rather than a branch beside a
    /// branch.
    async fn fail_wrapper_work(
        &self,
        stop: WrapperStop<'_>,
        recorder: Option<&mut RunRecorder<'_>>,
    ) -> RunError<B::Error> {
        let error = match stop.wrapper {
            crate::sync::WrapperOutcome::DeadlineExceeded => RunError::Expired {
                message: String::from("the declared lifetime expired during the workload"),
            },
            _ => RunError::WrapperFailed {
                message: String::from(crate::run::error::WRAPPER_FAILED_REASON),
            },
        };
        let teardown_error = self
            .cleanup_after_failure(stop.handle, stop.volume_id)
            .await
            .err();
        if let Some(active) = recorder {
            let note = teardown_error
                .as_ref()
                .map(|_| String::from(crate::run::error::TEARDOWN_FAILED_NOTE));
            active.record_teardown(note.is_none(), note, self.clock.as_ref());
        }
        error.with_teardown_note(teardown_error.as_ref())
    }

    /// Tears the completed work down and records the outcome.
    async fn finish_observed(
        &self,
        handle: crate::backend::InstanceHandle,
        observed: ObservedRun,
        mut recorder: Option<&mut RunRecorder<'_>>,
    ) -> Result<ObservedRun, RunError<B::Error>> {
        match self.teardown_observed(handle).await {
            Ok(()) => {
                if let Some(active) = recorder.as_deref_mut() {
                    active.record_teardown(true, None, self.clock.as_ref());
                }
                Ok(observed)
            }
            Err(err) => {
                let source = match err {
                    RunError::Teardown { source, .. } => source,
                    other => return Err(other),
                };
                // Provider text stays out of the manifest; the operator still
                // sees it on stderr.
                super::teardown_note::report_teardown_failure(&source);
                let note = String::from(crate::run::error::TEARDOWN_FAILED_NOTE);
                if let Some(active) = recorder {
                    active.record_teardown(false, Some(note), self.clock.as_ref());
                }
                Err(RunError::Teardown {
                    completed: Some(Box::new(observed)),
                    source,
                })
            }
        }
    }
}

/// Groups an unwrapped run request into the inputs the phases need.
///
/// A caller that stages nothing passes the request directly; both convenience
/// entry points build the same input value, so they cannot disagree about the
/// `staged` flag.
const fn unstaged_inputs<'a>(
    request: &'a crate::backend::InstanceRequest,
    source: &'a Utf8Path,
    remote_command: &'a str,
) -> RunInputs<'a> {
    RunInputs {
        request,
        source,
        remote_command,
        staged: false,
    }
}
