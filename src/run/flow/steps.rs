//! Readiness, phase sequencing, and teardown for one run.
//!
//! Each step returns to the single top-level exit, which runs the run's
//! ownership-aware cleanup from the ledger exactly once. Keeping the steps in
//! their own module leaves the orchestration entry points beside the types
//! they compose.

use std::{
    fmt::Display,
    sync::{Mutex, PoisonError},
};

use super::{RunScopeState, lock_state, outcome::RunTeardownError};
use crate::{
    backend::{Backend, InstanceHandle, InstanceNetworking, InstanceRequest},
    cancel::{Cancellation, until_cancelled},
    cleanup::CleanupReport,
    ownership::ResourceLedger,
    run::{
        CleanupOutcome,
        ObservedRun,
        RunError,
        RunOrchestrator,
        RunRecorder,
        RunStop,
        StepFailure,
        error::WRAPPER_FAILED_REASON,
        phases::SyncStep,
        support::{check_cancelled, check_gate},
    },
    sync::{CommandRunner, WorkspaceSource, WrapperOutcome},
    volume::VolumeBackend,
};

impl<B, R> RunOrchestrator<B, R>
where
    B: Backend + VolumeBackend,
    B::Error: Display + Send + Sync + std::error::Error + 'static,
    R: CommandRunner,
{
    /// Waits for readiness and runs every later phase against the borrowed
    /// handle.
    ///
    /// Readiness is the first step here so a new phase cannot be added ahead of
    /// the gate that makes the connection usable. The gate is checked after
    /// readiness, so a signal during the wait stops the probe and phases that
    /// follow.
    pub(super) async fn run_phases(
        &self,
        work: RunWork<'_>,
        state: &Mutex<RunScopeState>,
        mut recorder: Option<&mut RunRecorder<'_>>,
    ) -> Result<ObservedRun, StepFailure<B::Error>> {
        let RunWork {
            instance,
            request,
            source,
            remote_command,
            cancellation,
            staged,
        } = work;
        // A signal that arrived between allocation and readiness must stop the
        // comparison before it waits on a guest that may never be ready.
        if let Some(stop) = self.gate.stop() {
            return Err(StepFailure::Error(
                stop.into_error(stop.message("after provisioning")),
            ));
        }
        let networking = match until_cancelled(
            self.wait_for_readiness(instance, self.gate.deadline()),
            cancellation,
        )
        .await
        {
            Some(Ok(networking)) => networking,
            Some(Err(readiness)) => {
                // A readiness wait that outlived the declared lifetime is an
                // expiry even though its own diagnostic is a bootstrap error.
                // Checking the gate here keeps the manifest from recording
                // `failed` for a run the operator bounded by a lifetime.
                let error = self.gate.stop().map_or(readiness, |stop| {
                    stop.into_error(stop.message("during readiness"))
                });
                return Err(StepFailure::Error(error));
            }
            None => return Err(StepFailure::Cancelled),
        };
        lock_state(state).networking = Some(networking.clone());
        // Readiness is a fact the moment the wait succeeds, so it is recorded
        // before a stop check or the probe can delay it.
        if let Some(active) = recorder.as_deref_mut() {
            active.record_ready(self.clock.as_ref());
        }
        if let Some(stop) = self.gate.stop() {
            return Err(StepFailure::Error(
                stop.into_error(stop.message("after readiness")),
            ));
        }
        if let Some(active) = recorder.as_deref_mut() {
            let probe =
                crate::sync::probe_host_with_env(&self.syncer, &networking, self.env.as_ref());
            active.record_host(&probe);
        }
        let phase = RunPhase {
            networking: &networking,
            request,
            source,
            remote_command,
            sync_exact: staged,
        };
        self.prepare_and_run(&phase, cancellation, recorder).await
    }

    /// Runs ownership-aware cleanup as one provisioned teardown step.
    ///
    /// A verified report is kept for the caller to fold into the outcome; a
    /// failure or interruption is reported to the scope so the outcome can be
    /// composed with its residue.
    pub(super) async fn teardown_step(
        &self,
        ledger: &ResourceLedger,
        cancellation: &Cancellation,
        report: &Mutex<Option<CleanupReport>>,
    ) -> Result<(), RunTeardownError> {
        match self.cleanup(ledger, cancellation).await {
            CleanupOutcome::Completed(value) => {
                *report.lock().unwrap_or_else(PoisonError::into_inner) = Some(value);
                Ok(())
            }
            CleanupOutcome::Failed(failure) => Err(RunTeardownError::Failed(failure)),
            CleanupOutcome::Interrupted => Err(RunTeardownError::Interrupted),
        }
    }

    /// Runs every phase between readiness and cleanup.
    ///
    /// Split from the top level so the sequence reads as one list of phases and
    /// each failure path is named in one place. No phase cleans up: the single
    /// top-level exit does, from the ledger.
    async fn prepare_and_run(
        &self,
        phase: &RunPhase<'_>,
        cancellation: &Cancellation,
        mut recorder: Option<&mut RunRecorder<'_>>,
    ) -> Result<ObservedRun, StepFailure<B::Error>> {
        check_gate(&self.gate, "before preparing the instance")?;
        // An exact transfer deletes entries the source does not contain, so
        // resolve the destination on the guest before the cache is mounted or
        // anything is transferred. A rejected destination leaves the cache
        // intact and the provisioned scope tears the instance down.
        self.validate_exact_destination(phase)
            .map_err(StepFailure::Error)?;
        self.mount_volume_if_needed(phase.networking, phase.request)
            .map_err(StepFailure::Error)?;
        // Mounting the cache can change how a symlink on the guest resolves,
        // so check again before the exact transfer can prune the cache.
        self.validate_exact_destination(phase)
            .map_err(StepFailure::Error)?;

        check_gate(&self.gate, "before synchronization")?;
        check_cancelled(cancellation)?;
        let dest = self.syncer.destination_for(phase.networking);
        self.sync_step(
            SyncStep {
                source: phase.source,
                dest: &dest,
                exact: phase.sync_exact,
            },
            recorder.as_deref_mut(),
        )?;

        check_gate(&self.gate, "before the cloud-init wait")?;
        if phase.request.cloud_init_user_data.is_some() {
            self.wait_for_cloud_init(phase.networking, cancellation)
                .await?;
        }

        check_gate(&self.gate, "before the workload")?;
        check_cancelled(cancellation)?;
        let pre_stdout = self.run_hook(phase.networking, self.pre_workload_command.as_deref())?;
        check_gate(&self.gate, "before the workload")?;
        check_cancelled(cancellation)?;
        let output = self.run_remote(phase.networking, phase.remote_command, recorder)?;
        // A signal that arrived while the blocking SSH call ran killed the
        // child; the command's own status is then meaningless, and the run is
        // reported as cancelled rather than as a remote failure.
        check_cancelled(cancellation)?;
        check_gate(&self.gate, "after the workload")?;
        // A wrapper failure or a deadline stop is failed work, not a completed
        // workload whose sentinel is a status, so it returns an error here and
        // skips the post-workload hook rather than probing against no run.
        match output.wrapper {
            WrapperOutcome::WorkloadFinished => {}
            WrapperOutcome::DeadlineExceeded => {
                let stop = self.gate.stop().unwrap_or(RunStop::Expired);
                return Err(StepFailure::Error(
                    stop.into_error(stop.message("during the workload")),
                ));
            }
            WrapperOutcome::WrapperFailed => {
                return Err(StepFailure::Error(RunError::WrapperFailed {
                    message: String::from(WRAPPER_FAILED_REASON),
                }));
            }
        }
        let post_stdout = self.run_hook(phase.networking, self.post_workload_command.as_deref())?;
        Ok(ObservedRun {
            output,
            pre_stdout,
            post_stdout,
        })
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
}

/// The inputs one run's phases need after readiness is established.
///
/// Grouped so the phase sequence takes one argument rather than six, and so a
/// future phase cannot be added without deciding what it needs.
struct RunPhase<'a> {
    /// How to reach it.
    networking: &'a InstanceNetworking,
    /// The request that created it.
    request: &'a InstanceRequest,
    /// The workspace to synchronize.
    source: WorkspaceSource<'a>,
    /// The command to run.
    remote_command: &'a str,
    /// Whether the source is a staged tree that must be sent exactly.
    sync_exact: bool,
}

/// The helper and inputs the phase sequence needs.
pub(super) struct RunWork<'a> {
    /// The instance the phases act on.
    pub(super) instance: &'a InstanceHandle,
    /// The request that created it.
    pub(super) request: &'a InstanceRequest,
    /// The workspace to synchronize.
    pub(super) source: WorkspaceSource<'a>,
    /// The command to run.
    pub(super) remote_command: &'a str,
    /// Cancellation view shared with the signal listener.
    pub(super) cancellation: &'a Cancellation,
    /// Whether the source is a staged tree that must be sent exactly.
    pub(super) staged: bool,
}
