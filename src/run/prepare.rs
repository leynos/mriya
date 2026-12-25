//! The phase sequence between readiness and teardown.
//!
//! Kept apart from the orchestrator's lifecycle so the ordered list of phases
//! and each phase's failure path can be read as one sequence. No phase tears
//! the instance down: the provisioned scope does that once for every resolved
//! outcome.

use super::{
    ObservedRun,
    RunError,
    RunOrchestrator,
    RunPhase,
    RunRecorder,
    RunStop,
    phases::SyncTarget,
};
use crate::{
    backend::Backend,
    sync::{CommandRunner, SyncError},
};

impl<B, R> RunOrchestrator<B, R>
where
    B: Backend + crate::volume::VolumeBackend,
    B::Error: std::fmt::Display + Send + Sync + std::error::Error + 'static,
    R: CommandRunner,
{
    /// Runs every phase between readiness and teardown.
    ///
    /// The gate is checked at each boundary, so a signal during one step stops
    /// the next one from starting. The returned error is torn down by the
    /// provisioned scope.
    pub(super) async fn prepare_and_run(
        &self,
        phase: &RunPhase<'_>,
        mut recorder: Option<&mut RunRecorder<'_>>,
    ) -> Result<ObservedRun, RunError<B::Error>> {
        // Reborrow so the transfer can consume a recorder that the workload
        // phases use again afterwards.
        self.run_setup_phases(phase, recorder.as_deref_mut())
            .await?;
        self.run_workload_phases(phase, recorder)
    }

    /// Runs the cache, sync and cloud-init phases.
    async fn run_setup_phases(
        &self,
        phase: &RunPhase<'_>,
        recorder: Option<&mut RunRecorder<'_>>,
    ) -> Result<(), RunError<B::Error>> {
        check_gate(&self.gate, "before preparing the instance")?;
        // An exact transfer deletes entries the source does not contain, so
        // resolve the destination on the guest before the cache is mounted or
        // anything is transferred. A rejected destination leaves the cache
        // intact and the provisioned scope tears the instance down.
        self.validate_exact_destination(phase)?;
        self.mount_volume_if_needed(phase.networking, phase.request)?;
        // Mounting the cache can change how a symlink on the guest resolves,
        // so check again before the exact transfer can prune the cache.
        self.validate_exact_destination(phase)?;
        check_gate(&self.gate, "before synchronization")?;
        let destination = self.syncer.destination_for(phase.networking);
        self.sync(
            phase.source,
            SyncTarget {
                destination: &destination,
                exact: phase.sync_exact,
            },
            recorder,
        )?;
        check_gate(&self.gate, "before the cloud-init wait")?;
        if phase.request.cloud_init_user_data.is_some() {
            self.wait_for_cloud_init(phase.networking).await?;
        }
        Ok(())
    }

    /// Resolves a staged exact-transfer destination against the cache mount
    /// when the request attaches a cache volume.
    ///
    /// The check runs before the mount and again after it: mounting the volume
    /// can change how a guest symlink resolves to the mount.
    fn validate_exact_destination(&self, phase: &RunPhase<'_>) -> Result<(), RunError<B::Error>> {
        if phase.sync_exact && phase.request.volume_id.is_some() {
            self.validate_resolved_destination(phase.networking, phase.request)?;
        }
        Ok(())
    }

    /// Runs the optional hooks and the workload.
    fn run_workload_phases(
        &self,
        phase: &RunPhase<'_>,
        recorder: Option<&mut RunRecorder<'_>>,
    ) -> Result<ObservedRun, RunError<B::Error>> {
        check_gate(&self.gate, "before the workload")?;
        let pre_stdout = self.run_hook(phase, self.pre_workload_command.as_deref())?;
        check_gate(&self.gate, "before the workload")?;
        let output = self.run_remote(phase.networking, phase.remote_command, recorder)?;
        check_gate(&self.gate, "after the workload")?;
        // A wrapper that never started the workload leaves nothing to measure,
        // so the post-workload hook is skipped rather than reporting a probe
        // against no run.
        let workload_finished = output.wrapper == crate::sync::WrapperOutcome::WorkloadFinished;
        let post_stdout = if workload_finished {
            self.run_hook(phase, self.post_workload_command.as_deref())?
        } else {
            None
        };
        Ok(ObservedRun {
            output,
            pre_stdout,
            post_stdout,
        })
    }

    /// Runs an optional hook command.
    ///
    /// A hook that is not configured is not run at all: there is no empty
    /// command and no extra round trip. The wrapper's own outcome is checked
    /// before the exit status, because its sentinel is not a status the hook
    /// reported.
    fn run_hook(
        &self,
        phase: &RunPhase<'_>,
        hook: Option<&str>,
    ) -> Result<Option<String>, RunError<B::Error>> {
        let Some(command) = hook else {
            return Ok(None);
        };
        match self
            .syncer
            .run_remote_raw_with_env(phase.networking, command, self.env.as_ref())
        {
            Ok(output) => classify_hook_output(output, self.syncer.config().ssh_bin.as_str()),
            Err(err) => classify_hook_failure(err),
        }
    }
}

/// Stops a run whose gate has fired.
fn check_gate<E: std::error::Error + 'static>(
    gate: &super::RunGate,
    stage: &str,
) -> Result<(), RunError<E>> {
    gate.stop()
        .map_or_else(|| Ok(()), |stop| Err(stop.into_error(stop.message(stage))))
}

/// Classifies a hook run that produced output.
fn classify_hook_output<E: std::error::Error + 'static>(
    output: crate::sync::RemoteCommandOutput,
    program: &str,
) -> Result<Option<String>, RunError<E>> {
    match output.wrapper {
        crate::sync::WrapperOutcome::DeadlineExceeded => {
            Err(RunStop::Expired
                .into_error(String::from("the hook stopped at the declared lifetime")))
        }
        crate::sync::WrapperOutcome::WrapperFailed => Err(RunError::WrapperFailed {
            message: String::from(crate::run::error::WRAPPER_FAILED_REASON),
        }),
        // A hook that exits non-zero has not done its job: its output may be a
        // partial probe or no probe at all, and a benchmark must not record a
        // measurement the hook did not make.
        crate::sync::WrapperOutcome::WorkloadFinished if output.exit_code == Some(0) => {
            Ok(Some(output.stdout))
        }
        crate::sync::WrapperOutcome::WorkloadFinished => {
            let status = output
                .exit_code
                .map_or_else(|| String::from("unknown"), |code| code.to_string());
            let err = SyncError::CommandFailure {
                program: program.to_owned(),
                status: output.exit_code,
                status_text: status,
                stderr: output.stderr,
            };
            Err(RunError::Remote {
                message: err.to_string(),
                source: err,
            })
        }
    }
}

/// Classifies a hook run that failed before producing output.
fn classify_hook_failure<E: std::error::Error + 'static>(
    err: SyncError,
) -> Result<Option<String>, RunError<E>> {
    if matches!(&err, SyncError::DeadlineExceeded { .. }) {
        Err(RunStop::Expired.into_error(err.to_string()))
    } else {
        Err(RunError::Remote {
            message: err.to_string(),
            source: err,
        })
    }
}
