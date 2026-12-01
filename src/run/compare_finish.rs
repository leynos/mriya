//! Finishing a paired comparison: teardown and its recorded outcome.
//!
//! Kept apart from the schedule so every exit from the comparison reaches one
//! of these paths, and each path records the status it actually established.

use super::{
    PairedOutcome,
    RunError,
    RunOrchestrator,
    RunRecorder,
    compare_support::{PairedResources, StopReport},
};
use crate::{
    backend::{Backend, InstanceHandle},
    provenance::RunStatus,
    sync::CommandRunner,
};

impl<B, R> RunOrchestrator<B, R>
where
    B: Backend,
    B::Error: std::fmt::Display + Send + Sync + std::error::Error + 'static,
    R: CommandRunner,
{
    /// Tears the instance down and records a stop.
    pub(super) async fn record_stop_with_teardown(
        &self,
        resources: &PairedResources<'_>,
        recorder: &mut RunRecorder<'_>,
        report: StopReport<'_>,
    ) -> PairedOutcome {
        let stop_message = report.stop.message(report.stage);
        let message = self
            .destroy_with_note(resources.handle, &stop_message, Some(&mut *recorder))
            .await;
        recorder.finish(report.stop.status(), Some(1), Some(message));
        PairedOutcome { exit_code: 1 }
    }

    /// Tears down after a command failure and records its status.
    pub(super) async fn finish_command_failure(
        &self,
        resources: &PairedResources<'_>,
        recorder: &mut RunRecorder<'_>,
        exit_code: i32,
    ) -> Result<PairedOutcome, RunError<B::Error>> {
        match self.teardown_observed(resources.handle.clone()).await {
            Ok(()) => {
                recorder.record_teardown(true, None);
                recorder.finish(RunStatus::CommandFailed, Some(exit_code), None);
                Ok(PairedOutcome { exit_code })
            }
            Err(err) => {
                // The workload failed *and* teardown failed. Reporting only
                // the workload's status would hide a resource that may still
                // be billing, so the operator sees both.
                recorder.record_teardown(false, Some(err.to_string()));
                let message = format!(
                    "the workload exited with status {exit_code}; additionally, teardown failed:                      {err}"
                );
                recorder.finish(
                    RunStatus::CommandFailed,
                    Some(exit_code),
                    Some(message.clone()),
                );
                Err(RunError::TeardownAfterWorkload { exit_code, message })
            }
        }
    }

    /// Tears down after every invocation succeeded and records completion.
    pub(super) async fn finish_comparison(
        &self,
        resources: &PairedResources<'_>,
        recorder: &mut RunRecorder<'_>,
    ) -> Result<PairedOutcome, RunError<B::Error>> {
        self.teardown_after_schedule(resources.handle.clone(), recorder)
            .await?;
        recorder.finish(RunStatus::Completed, Some(0), None);
        Ok(PairedOutcome { exit_code: 0 })
    }

    /// Tears down and records the result, returning a failure when it fails.
    async fn teardown_after_schedule(
        &self,
        handle: InstanceHandle,
        recorder: &mut RunRecorder<'_>,
    ) -> Result<(), RunError<B::Error>> {
        match self.teardown_observed(handle).await {
            Ok(()) => {
                recorder.record_teardown(true, None);
                Ok(())
            }
            Err(err) => {
                recorder.record_teardown(false, Some(err.to_string()));
                recorder.finish(err.status(), None, Some(err.manifest_message()));
                Err(err)
            }
        }
    }
}
