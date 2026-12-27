//! Instance creation and the ledger-owning phase entry points.
//!
//! A create may have succeeded after a cancelled future was dropped, so a
//! cancellation marks the outcome unknown before cleanup; every failed create
//! still runs ownership-aware cleanup because the backend records every
//! resource the provider confirmed, including on its error path.

use std::{fmt::Display, sync::Mutex};

use super::{
    RunScopeState,
    outcome::{StepFailureInputs, cleanup_outcome, compose_step_failure},
    steps::RunWork,
    take_report,
};
use crate::{
    backend::{Backend, InstanceHandle, InstanceRequest},
    cancel::{Cancellation, until_cancelled},
    ownership::ResourceLedger,
    provisioned::{self, ProvisionedFailure},
    run::{
        ObservedRun,
        RunError,
        RunInputs,
        RunOrchestrator,
        RunRecorder,
        finish::{CancelledContext, RunFailureInputs, finish_cancelled, finish_failure},
    },
    sync::{CommandRunner, WorkspaceSource},
    volume::VolumeBackend,
};

/// The inputs one instance-create step takes.
pub(super) struct CreateInstance<'a> {
    /// The request to provision.
    pub(super) request: &'a InstanceRequest,
    /// The run's ownership ledger.
    pub(super) ledger: &'a ResourceLedger,
    /// The caller's cancellation view.
    pub(super) cancellation: &'a Cancellation,
}

impl<B, R> RunOrchestrator<B, R>
where
    B: Backend + VolumeBackend,
    B::Error: Display + Send + Sync + std::error::Error + 'static,
    R: CommandRunner,
{
    /// Rejects a run stopped before provisioning or staging a bad destination.
    pub(super) fn check_before_provisioning(
        &self,
        request: &InstanceRequest,
        staged: bool,
    ) -> Result<(), RunError<B::Error>> {
        if let Some(stop) = self.gate.stop() {
            return Err(stop.into_error(stop.message("before provisioning")));
        }
        if staged {
            super::super::destination::validate_recorded_destination::<B::Error>(
                request,
                self.syncer.config(),
            )?;
        }
        Ok(())
    }

    /// Creates the instance and reports it, cleaning up when creation fails.
    ///
    /// The create may have succeeded after a cancelled future was dropped, so
    /// a cancellation marks the outcome unknown before cleanup. A failed create
    /// still runs ownership-aware cleanup because the backend records every
    /// resource the provider confirmed, including on its error path.
    pub(super) async fn create_instance(
        &self,
        inputs: CreateInstance<'_>,
        recorder: Option<&mut RunRecorder<'_>>,
    ) -> Result<InstanceHandle, RunError<B::Error>> {
        let CreateInstance {
            request,
            ledger,
            cancellation,
        } = inputs;
        let created = until_cancelled(
            self.observe_async(
                crate::bench::record::PhaseKind::Allocate,
                self.backend.create(request, ledger),
            ),
            cancellation,
        )
        .await;
        let handle = match created {
            None => {
                // The create may have reached the provider. The in-flight marker
                // remains recorded, so a failed unknown-outcome write keeps the
                // journal for recovery and is reported as a warning.
                ledger.mark_outcome_unknown_tolerant();
                let outcome = self.cleanup(ledger, cancellation).await;
                return Err(finish_cancelled(
                    ledger,
                    CancelledContext {
                        primary: None,
                        warnings: Vec::new(),
                    },
                    cancellation,
                    outcome,
                ));
            }
            Some(Err(error)) => {
                let outcome = self.cleanup(ledger, cancellation).await;
                return Err(finish_failure(
                    ledger,
                    RunFailureInputs {
                        primary: RunError::Provision(error),
                        warnings: Vec::new(),
                    },
                    cancellation,
                    outcome,
                ));
            }
            Some(Ok(handle)) => handle,
        };
        self.report_created(&handle, request);
        if let Some(active) = recorder {
            active.record_created(
                &handle,
                |kind| self.backend.volume_type_name(kind),
                self.clock.as_ref(),
            );
        }
        Ok(handle)
    }

    /// Runs every phase with a scratch ledger, keeping the handle.
    ///
    /// The ledger is returned with the handle: the caller owns the teardown
    /// and must be able to clean up exactly what this run recorded.
    pub(super) async fn execute_phases_scratch(
        &self,
        request: &InstanceRequest,
        source: WorkspaceSource<'_>,
        remote_command: &str,
    ) -> Result<(InstanceHandle, ResourceLedger, ObservedRun), RunError<B::Error>> {
        let scratch = super::ScratchRun::new(request, self.scratch_cancellation());
        let inputs = scratch.inputs(request, source, remote_command);
        let (handle, observed) = self.execute_phases_owned(inputs, None).await?;
        Ok((handle, scratch.ledger, observed))
    }

    /// Runs every phase with the caller's ledger, keeping the handle.
    pub(super) async fn execute_phases_owned(
        &self,
        inputs: RunInputs<'_>,
        mut recorder: Option<&mut RunRecorder<'_>>,
    ) -> Result<(InstanceHandle, ObservedRun), RunError<B::Error>> {
        let RunInputs {
            request,
            ledger,
            source,
            remote_command,
            cancellation,
            staged,
        } = inputs;
        self.check_before_provisioning(request, staged)?;
        let handle = self
            .create_instance(
                CreateInstance {
                    request,
                    ledger,
                    cancellation,
                },
                recorder.as_deref_mut(),
            )
            .await?;

        let report = Mutex::new(None);
        let state = Mutex::new(RunScopeState::default());
        let work = async |instance: &InstanceHandle| {
            self.run_phases(
                RunWork {
                    instance,
                    request,
                    source,
                    remote_command,
                    cancellation,
                    staged,
                },
                &state,
                recorder.as_deref_mut(),
            )
            .await
        };
        let mut teardown =
            async |_instance, _cause| self.teardown_step(ledger, cancellation, &report).await;
        match provisioned::run_or_destroy(handle, work, &mut teardown).await {
            Ok((instance, observed)) => Ok((instance, observed)),
            Err(ProvisionedFailure::WorkFailed {
                error,
                teardown: teardown_result,
            }) => {
                let outcome = cleanup_outcome(teardown_result, take_report(&report));
                Err(compose_step_failure(StepFailureInputs {
                    ledger,
                    error,
                    warnings: Vec::new(),
                    cancellation,
                    outcome,
                }))
            }
            Err(ProvisionedFailure::TeardownFailed { completed, .. }) => match completed {},
        }
    }
}
