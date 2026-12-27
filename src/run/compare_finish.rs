//! Finishing a paired comparison: teardown and its recorded outcome.
//!
//! Kept apart from the schedule so every exit from the comparison reaches one
//! of these paths, and each path records the status it actually established.

use super::{
    ObservedRun,
    PairedOutcome,
    RunError,
    RunOrchestrator,
    RunRecorder,
    compare_support::{PairedResources, StopReport},
    compare_teardown::ComparisonTarget,
};
use crate::{backend::Backend, provenance::RunStatus, sync::CommandRunner};

impl<B, R> RunOrchestrator<B, R>
where
    B: Backend + crate::volume::VolumeBackend,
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
            .destroy_with_note(
                ComparisonTarget::new(resources.ledger),
                &stop_message,
                Some(&mut *recorder),
            )
            .await;
        recorder.finish(
            crate::provenance::OutcomeRecord::new(report.stop.status(), Some(1), Some(message)),
            self.clock.as_ref(),
        );
        PairedOutcome { exit_code: 1 }
    }

    /// Tears down after a command failure and records its status.
    pub(super) async fn finish_command_failure(
        &self,
        resources: &PairedResources<'_>,
        recorder: &mut RunRecorder<'_>,
        exit_code: i32,
    ) -> Result<PairedOutcome, RunError<B::Error>> {
        let cancellation = self.scratch_cancellation();
        match self
            .teardown_with_cancellation(resources.handle.clone(), resources.ledger, &cancellation)
            .await
        {
            Ok(()) => {
                recorder.record_teardown(true, None, self.clock.as_ref());
                recorder.finish(
                    crate::provenance::OutcomeRecord::new(
                        RunStatus::CommandFailed,
                        Some(exit_code),
                        None,
                    ),
                    self.clock.as_ref(),
                );
                Ok(PairedOutcome { exit_code })
            }
            Err(err) => {
                let source = match err {
                    RunError::Teardown { source, .. } => source,
                    other => return Err(other),
                };
                // The workload failed *and* teardown failed. Reporting only
                // the workload's status would hide a resource that may still
                // be billing, so the operator sees both. Provider text stays
                // on stderr; the manifest carries a fixed note.
                super::teardown_note::report_teardown_failure(&source);
                let note = String::from(crate::run::error::TEARDOWN_FAILED_NOTE);
                recorder.record_teardown(false, Some(note.clone()), self.clock.as_ref());
                let message = format!(
                    concat!(
                        "the workload exited with status {exit_code}; additionally, ",
                        "teardown failed: {note}"
                    ),
                    exit_code = exit_code,
                    note = note
                );
                recorder.finish(
                    crate::provenance::OutcomeRecord::new(
                        RunStatus::CommandFailed,
                        Some(exit_code),
                        Some(message),
                    ),
                    self.clock.as_ref(),
                );
                // The workload's own exit status survives the teardown
                // failure, so the CLI can report it beside the infrastructure
                // error and a caller reading `exit_code()` sees the status the
                // manifest recorded.
                Err(RunError::Teardown {
                    completed: Some(Box::new(ObservedRun {
                        output: crate::sync::RemoteCommandOutput {
                            exit_code: Some(exit_code),
                            stdout: String::new(),
                            stderr: String::new(),
                            wrapper: crate::sync::WrapperOutcome::WorkloadFinished,
                        },
                        pre_stdout: None,
                        post_stdout: None,
                    })),
                    source,
                    warnings: Vec::new(),
                })
            }
        }
    }

    /// Tears down after every invocation succeeded and records completion.
    pub(super) async fn finish_comparison(
        &self,
        resources: &PairedResources<'_>,
        recorder: &mut RunRecorder<'_>,
    ) -> Result<PairedOutcome, RunError<B::Error>> {
        self.teardown_after_schedule(resources, recorder).await?;
        recorder.finish(
            crate::provenance::OutcomeRecord::new(RunStatus::Completed, Some(0), None),
            self.clock.as_ref(),
        );
        Ok(PairedOutcome { exit_code: 0 })
    }

    /// Tears down and records the result, returning a failure when it fails.
    async fn teardown_after_schedule(
        &self,
        resources: &PairedResources<'_>,
        recorder: &mut RunRecorder<'_>,
    ) -> Result<(), RunError<B::Error>> {
        let cancellation = self.scratch_cancellation();
        match self
            .teardown_with_cancellation(resources.handle.clone(), resources.ledger, &cancellation)
            .await
        {
            Ok(()) => {
                recorder.record_teardown(true, None, self.clock.as_ref());
                Ok(())
            }
            Err(err) => {
                super::teardown_note::report_teardown_failure(&err);
                recorder.record_teardown(
                    false,
                    Some(String::from(crate::run::error::TEARDOWN_FAILED_NOTE)),
                    self.clock.as_ref(),
                );
                recorder.finish(
                    crate::provenance::OutcomeRecord::new(
                        err.status(),
                        None,
                        Some(err.manifest_message()),
                    ),
                    self.clock.as_ref(),
                );
                Err(err)
            }
        }
    }
}
