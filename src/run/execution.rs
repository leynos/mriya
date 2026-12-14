//! Run execution: the workflow, observation and recorded outcome.
//!
//! These methods drive the phases and teardown; the builder and accessors stay
//! in the parent module so the orchestrator's construction reads in one place.

use std::fmt::Display;

use camino::Utf8Path;

use super::{ObservedRun, RunError, RunInputs, RunOrchestrator, RunRecorder, RunStop};
use crate::{
    backend::Backend,
    provenance::RunStatus,
    sync::{CommandRunner, RemoteCommandOutput},
};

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
        recorder.record_request(inputs.request, self.syncer.config(), |kind| {
            self.backend.volume_type_name(kind)
        });
        if let Some(stop) = self.gate.stop() {
            let message = stop.message("before provisioning");
            recorder.finish(
                crate::provenance::OutcomeRecord::new(stop.status(), None, Some(message.clone())),
                self.clock,
            );
            return Err(stop.into_error(message));
        }
        match self.execute_inner(inputs, Some(&mut *recorder)).await {
            Ok(observed) => {
                // The bounded wrapper reports its own outcome separately from
                // the workload's status, so neither a deadline stop nor a
                // wrapper failure is recorded as the workload's failure.
                if let Some(error) = self.record_wrapper_outcome(recorder, &observed.output) {
                    return Err(error);
                }
                let exit_code = observed.output.exit_code;
                let status = if exit_code == Some(0) {
                    RunStatus::Completed
                } else {
                    RunStatus::CommandFailed
                };
                recorder.finish(
                    crate::provenance::OutcomeRecord::new(status, exit_code, None),
                    self.clock,
                );
                Ok(observed.output)
            }
            Err(err) => {
                let status = err.status();
                recorder.finish(
                    crate::provenance::OutcomeRecord::new(
                        status,
                        None,
                        Some(err.manifest_message()),
                    ),
                    self.clock,
                );
                Err(err)
            }
        }
    }

    /// Records the wrapper's own outcome, returning the error it implies.
    ///
    /// A workload result leaves no error; a deadline stop or wrapper failure
    /// is recorded against the run and returned so the caller does not report
    /// the wrapper's sentinel as the workload's exit status.
    fn record_wrapper_outcome(
        &self,
        recorder: &mut RunRecorder<'_>,
        output: &RemoteCommandOutput,
    ) -> Option<RunError<B::Error>> {
        match output.wrapper {
            crate::sync::WrapperOutcome::WorkloadFinished => None,
            crate::sync::WrapperOutcome::DeadlineExceeded => {
                let stop = self.gate.stop().unwrap_or(RunStop::Expired);
                let message = stop.message("during the workload");
                recorder.finish(
                    crate::provenance::OutcomeRecord::new(
                        stop.status(),
                        Some(1),
                        Some(message.clone()),
                    ),
                    self.clock,
                );
                Some(stop.into_error(message))
            }
            crate::sync::WrapperOutcome::WrapperFailed => {
                let message = String::from(crate::run::error::WRAPPER_FAILED_REASON);
                recorder.finish(
                    crate::provenance::OutcomeRecord::new(
                        RunStatus::Failed,
                        None,
                        Some(message.clone()),
                    ),
                    self.clock,
                );
                Some(RunError::WrapperFailed { message })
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
        match self.teardown_observed(handle).await {
            Ok(()) => {
                if let Some(active) = recorder.as_deref_mut() {
                    active.record_teardown(true, None, self.clock);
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
                    active.record_teardown(false, Some(note), self.clock);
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
