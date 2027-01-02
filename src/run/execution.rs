//! Run execution: explicit inputs, observation and recorded outcomes.
//!
//! These entry points drive the phases and teardown for a caller that already
//! holds a ledger and cancellation view; the builder and accessors stay in the
//! parent module so the orchestrator's construction reads in one place.

use std::fmt::Display;

use super::{ObservedRun, RunError, RunInputs, RunOrchestrator, RunRecorder};
use crate::{
    backend::Backend,
    provenance::{OutcomeRecord, RunStatus},
    sync::{CommandRunner, RemoteCommandOutput},
};

impl<B, R> RunOrchestrator<B, R>
where
    B: Backend + crate::volume::VolumeBackend,
    B::Error: Display + Send + Sync + std::error::Error + 'static,
    R: CommandRunner,
{
    /// Runs the workflow from an explicit [`RunInputs`].
    ///
    /// # Errors
    ///
    /// Returns the same failures as [`RunOrchestrator::execute`].
    pub async fn execute_inputs(
        &self,
        inputs: &RunInputs<'_>,
    ) -> Result<RemoteCommandOutput, RunError<B::Error>> {
        self.execute_owned_observed(*inputs, None)
            .await
            .map(|(observed, _warnings)| observed.output)
    }

    /// Runs the workflow from explicit inputs and returns the observed run.
    ///
    /// # Errors
    ///
    /// Returns the same failures as [`RunOrchestrator::execute_observed`].
    pub async fn execute_observed_inputs(
        &self,
        inputs: &RunInputs<'_>,
    ) -> Result<ObservedRun, RunError<B::Error>> {
        self.execute_owned_observed(*inputs, None)
            .await
            .map(|(observed, _warnings)| observed)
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
                OutcomeRecord::new(stop.status(), None, Some(message.clone())),
                self.clock.as_ref(),
            );
            return Err(stop.into_error(message));
        }
        match self
            .execute_owned_observed(*inputs, Some(&mut *recorder))
            .await
        {
            Ok((observed, _warnings)) => {
                // The phase sequence has already classified the wrapper: a
                // deadline stop or wrapper failure returns as failed work, so
                // only a genuine workload result reaches this arm.
                let exit_code = observed.output.exit_code;
                let status = if exit_code == Some(0) {
                    RunStatus::Completed
                } else {
                    RunStatus::CommandFailed
                };
                recorder.finish(
                    OutcomeRecord::new(status, exit_code, None),
                    self.clock.as_ref(),
                );
                Ok(observed.output)
            }
            Err(err) => {
                let status = err.status();
                recorder.finish(
                    OutcomeRecord::new(status, err.exit_code(), Some(err.manifest_message())),
                    self.clock.as_ref(),
                );
                Err(err)
            }
        }
    }
}
