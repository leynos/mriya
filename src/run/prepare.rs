//! The phase sequence between readiness and teardown.
//!
//! Kept apart from the orchestrator's lifecycle so the ordered list of phases
//! and each phase's failure path can be read as one sequence.

use super::{ObservedRun, RunError, RunOrchestrator, RunPhase, RunRecorder, RunStop};
use crate::{
    backend::Backend,
    sync::{CommandRunner, SyncError},
};

impl<B, R> RunOrchestrator<B, R>
where
    B: Backend,
    B::Error: std::fmt::Display + Send + Sync + std::error::Error + 'static,
    R: CommandRunner,
{
    /// Runs every phase between readiness and teardown.
    ///
    /// Split from [`RunOrchestrator::execute_observed`] so the sequence reads
    /// as one list of phases and each failure path is named in one place.
    pub(super) async fn prepare_and_run(
        &self,
        phase: &RunPhase<'_>,
        mut recorder: Option<&mut RunRecorder<'_>>,
    ) -> Result<ObservedRun, RunError<B::Error>> {
        self.run_setup_phases(phase, recorder.as_deref_mut())
            .await?;
        self.run_workload_phases(phase, recorder).await
    }

    /// Runs the cache, sync and cloud-init phases.
    async fn run_setup_phases(
        &self,
        phase: &RunPhase<'_>,
        mut recorder: Option<&mut RunRecorder<'_>>,
    ) -> Result<(), RunError<B::Error>> {
        self.check_gate_or_destroy(
            phase,
            "before preparing the instance",
            recorder.as_deref_mut(),
        )
        .await?;
        self.mount_volume_if_needed(&phase.volume_phase(), recorder.as_deref_mut())
            .await?;
        self.check_gate_or_destroy(phase, "before synchronization", recorder.as_deref_mut())
            .await?;
        let dest = self.syncer.destination_for(phase.networking);
        self.sync_or_destroy(phase, &dest, recorder.as_deref_mut())
            .await?;
        self.check_gate_or_destroy(phase, "before the cloud-init wait", recorder.as_deref_mut())
            .await?;
        if phase.request.cloud_init_user_data.is_some() {
            self.wait_for_cloud_init(&phase.volume_phase(), recorder)
                .await?;
        }
        Ok(())
    }

    /// Runs the optional hooks and the workload.
    async fn run_workload_phases(
        &self,
        phase: &RunPhase<'_>,
        mut recorder: Option<&mut RunRecorder<'_>>,
    ) -> Result<ObservedRun, RunError<B::Error>> {
        self.check_gate_or_destroy(phase, "before the workload", recorder.as_deref_mut())
            .await?;
        let pre_stdout = self
            .run_hook_or_destroy(
                phase,
                self.pre_workload_command.as_deref(),
                recorder.as_deref_mut(),
            )
            .await?;
        self.check_gate_or_destroy(phase, "before the workload", recorder.as_deref_mut())
            .await?;
        let output = self
            .run_remote_or_destroy(phase, recorder.as_deref_mut())
            .await?;
        self.check_gate_or_destroy(phase, "after the workload", recorder.as_deref_mut())
            .await?;
        let post_stdout = self
            .run_hook_or_destroy(phase, self.post_workload_command.as_deref(), recorder)
            .await?;
        Ok(ObservedRun {
            output,
            pre_stdout,
            post_stdout,
        })
    }

    /// Stops a run whose gate has fired, tearing the instance down first.
    ///
    /// The teardown result is folded into the returned error message, so an
    /// interrupt that also failed to destroy the instance names both outcomes.
    async fn check_gate_or_destroy(
        &self,
        phase: &RunPhase<'_>,
        stage: &str,
        recorder: Option<&mut RunRecorder<'_>>,
    ) -> Result<(), RunError<B::Error>> {
        let Some(stop) = self.gate.stop() else {
            return Ok(());
        };
        let stop_message = stop.message(stage);
        let message = self
            .destroy_with_note(phase.handle, &stop_message, recorder)
            .await;
        Err(stop.into_error(message))
    }

    /// Runs an optional hook command, destroying the instance if it cannot run.
    ///
    /// A hook that is not configured is not run at all: there is no empty
    /// command and no extra round trip.
    async fn run_hook_or_destroy(
        &self,
        phase: &RunPhase<'_>,
        hook: Option<&str>,
        recorder: Option<&mut RunRecorder<'_>>,
    ) -> Result<Option<String>, RunError<B::Error>> {
        let Some(command) = hook else {
            return Ok(None);
        };
        match self.syncer.run_remote_raw(phase.networking, command) {
            // A hook that exits non-zero has not done its job: its output may
            // be a partial probe or no probe at all, and a benchmark must not
            // record a measurement the hook did not make.
            Ok(output) if output.exit_code == Some(0) => Ok(Some(output.stdout)),
            Ok(output) => {
                let status = output
                    .exit_code
                    .map_or_else(|| String::from("unknown"), |code| code.to_string());
                let err = SyncError::CommandFailure {
                    program: self.syncer.config().ssh_bin.clone(),
                    status: output.exit_code,
                    status_text: status,
                    stderr: output.stderr,
                };
                let message = self.destroy_with_note(phase.handle, &err, recorder).await;
                Err(RunError::Remote {
                    message,
                    source: err,
                })
            }
            Err(err) => {
                let stopped_at_deadline = matches!(&err, SyncError::DeadlineExceeded { .. });
                let message = self.destroy_with_note(phase.handle, &err, recorder).await;
                if stopped_at_deadline {
                    Err(RunStop::Expired.into_error(message))
                } else {
                    Err(RunError::Remote {
                        message,
                        source: err,
                    })
                }
            }
        }
    }
}
