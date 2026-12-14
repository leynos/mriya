//! Paired comparison of two sources on one instance.
//!
//! A paired comparison needs both arms to run on the same host, alternately,
//! so hardware differences are not mistaken for a code difference. This module
//! provisions one instance, transfers each arm once into its own directory, and
//! then runs an A/B, B/A, A/B ... schedule. Each invocation is recorded with its
//! round, arm, position and exit code; the first non-zero exit stops the
//! comparison and the instance is always torn down.

use std::time::Instant;

pub use super::compare_support::PairedRequest;
use super::{
    PairedArmSchedule,
    RunError,
    RunOrchestrator,
    RunRecorder,
    RunStop,
    compare_support::{
        InvocationOutcome,
        PairedInvocation,
        PairedResources,
        StopReport,
        announce,
        authenticated_outcome,
        record_invocation,
        record_stop_without_instance,
        request_deadline,
        validate_arm_destinations,
        validate_arms,
        validate_deadlines,
    },
    compare_teardown::ComparisonTarget,
    probe_host,
};
use crate::{
    backend::{Backend, InstanceHandle, InstanceNetworking, InstanceRequest},
    bench::record::PhaseKind,
    provenance::StagedSource,
    sync::CommandRunner,
};

/// One invocation's raw result and its authenticated wrapper outcome.
struct InvocationExecution {
    /// What the runner returned.
    result: Result<crate::sync::RemoteCommandOutput, crate::sync::SyncError>,
    /// Wrapper outcome authenticated from the result and its channel.
    wrapper: crate::sync::WrapperOutcome,
}

/// One named source in a comparison.
#[derive(Debug)]
pub struct PairedArm {
    /// Arm name, used as the remote directory and manifest label.
    pub name: String,
    /// The staged tree this arm runs.
    pub source: StagedSource,
}

/// What a completed comparison reports to the caller.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PairedOutcome {
    /// Process exit code the comparison should return.
    pub exit_code: i32,
}

impl<B, R> RunOrchestrator<B, R>
where
    B: Backend + crate::volume::VolumeBackend,
    B::Error: std::fmt::Display + Send + Sync + std::error::Error + 'static,
    R: CommandRunner,
{
    /// Runs two arms alternately on one instance and records every invocation.
    ///
    /// # Errors
    ///
    /// Returns [`RunError`] when provisioning, readiness, synchronization,
    /// remote execution or teardown fails. A workload's own non-zero exit is an
    /// outcome, not an error: it stops the schedule and becomes the returned
    /// process status.
    pub async fn execute_paired(
        &self,
        spec: &PairedRequest<'_>,
        recorder: &mut RunRecorder<'_>,
    ) -> Result<PairedOutcome, RunError<B::Error>> {
        validate_arms(spec.arms, spec.pairs)?;
        validate_arm_destinations(self.syncer.config(), spec.request, spec.arms)?;
        validate_deadlines(
            self.syncer.command_deadline(),
            self.gate
                .deadline()
                .or_else(|| request_deadline(spec.request).ok().flatten()),
        )?;
        if let Some(stop) = self.stop_now(spec.request) {
            return Ok(record_stop_without_instance(
                recorder,
                StopReport {
                    stop,
                    stage: "before provisioning",
                },
                self.clock,
            ));
        }

        let (handle, networking) = match self.create_paired_instance(spec.request, recorder).await {
            Ok(created) => created,
            Err(err) => {
                recorder.finish(
                    crate::provenance::OutcomeRecord::new(
                        err.status(),
                        None,
                        Some(err.manifest_message()),
                    ),
                    self.clock,
                );
                return Err(err);
            }
        };
        let resources = PairedResources {
            handle: &handle,
            networking: &networking,
            arms: spec.arms,
            request: spec.request,
        };
        if let Err(err) = self
            .prepare_paired(spec.request, &resources, recorder)
            .await
        {
            recorder.finish(
                crate::provenance::OutcomeRecord::new(
                    err.status(),
                    None,
                    Some(err.manifest_message()),
                ),
                self.clock,
            );
            return Err(err);
        }
        self.run_paired_schedule(spec, &resources, recorder).await
    }

    /// Creates the instance and waits for readiness.
    async fn create_paired_instance(
        &self,
        request: &InstanceRequest,
        recorder: &mut RunRecorder<'_>,
    ) -> Result<(InstanceHandle, InstanceNetworking), RunError<B::Error>> {
        let handle = self
            .observe_async(PhaseKind::Allocate, self.backend.create(request))
            .await
            .map_err(RunError::Provision)?;
        self.report_created(&handle, request);
        recorder.record_created(&handle, |kind| self.backend.volume_type_name(kind));

        // A signal between the create response and readiness must stop the
        // comparison before it waits on a guest that may never be ready.
        if let Some(stop) = self.stop_now(request) {
            let message = self
                .destroy_with_note(
                    ComparisonTarget::new(&handle, request.volume_id.as_deref()),
                    &stop.message("after provisioning"),
                    Some(&mut *recorder),
                )
                .await;
            return Err(stop.into_error(message));
        }

        let networking = match self.wait_for_readiness(&handle).await {
            Ok(networking) => networking,
            Err(err) => {
                return Err(self
                    .fail_after_teardown(
                        ComparisonTarget::new(&handle, request.volume_id.as_deref()),
                        err,
                        Some(&mut *recorder),
                    )
                    .await);
            }
        };
        recorder.record_ready(self.clock);
        if let Some(stop) = self.stop_now(request) {
            let message = self
                .destroy_with_note(
                    ComparisonTarget::new(&handle, request.volume_id.as_deref()),
                    &stop.message("after readiness"),
                    Some(&mut *recorder),
                )
                .await;
            return Err(stop.into_error(message));
        }
        recorder.record_host(&probe_host(&self.syncer, &networking));
        Ok((handle, networking))
    }

    /// Runs the alternating schedule, tearing down on every outcome.
    async fn run_paired_schedule(
        &self,
        spec: &PairedRequest<'_>,
        resources: &PairedResources<'_>,
        recorder: &mut RunRecorder<'_>,
    ) -> Result<PairedOutcome, RunError<B::Error>> {
        for scheduled in PairedArmSchedule::schedule(spec.pairs) {
            if let Some(stop) = self.stop_now(spec.request) {
                return Ok(self
                    .record_stop_with_teardown(
                        resources,
                        recorder,
                        StopReport {
                            stop,
                            stage: "before the next comparison invocation",
                        },
                    )
                    .await);
            }
            let deadline = self
                .gate
                .deadline()
                .or_else(|| request_deadline(spec.request).ok().flatten());
            let invocation = PairedInvocation {
                resources: *resources,
                remote_command: spec.remote_command,
                scheduled,
                deadline,
            };
            match self.run_paired_invocation(&invocation, recorder).await {
                Ok(Some(exit_code)) => {
                    return self
                        .finish_command_failure(resources, recorder, exit_code)
                        .await;
                }
                Ok(None) => {}
                Err(err) => {
                    recorder.finish(
                        crate::provenance::OutcomeRecord::new(
                            err.status(),
                            None,
                            Some(err.manifest_message()),
                        ),
                        self.clock,
                    );
                    return Err(err);
                }
            }
        }
        // The last invocation can succeed while a signal arrives during it;
        // the final boundary is what turns that into an interrupt rather than
        // a completed comparison.
        if let Some(stop) = self.stop_now(spec.request) {
            return Ok(self
                .record_stop_with_teardown(
                    resources,
                    recorder,
                    StopReport {
                        stop,
                        stage: "after the final comparison invocation",
                    },
                )
                .await);
        }
        self.finish_comparison(resources, recorder).await
    }

    /// Runs one scheduled invocation, returning its non-zero exit code when it
    /// failed.
    async fn run_paired_invocation(
        &self,
        invocation: &PairedInvocation<'_>,
        recorder: &mut RunRecorder<'_>,
    ) -> Result<Option<i32>, RunError<B::Error>> {
        let Some(arm) = invocation
            .resources
            .arms
            .get(invocation.scheduled.arm_index)
        else {
            return Err(RunError::InvalidCompare {
                message: format!("schedule named arm {}", invocation.scheduled.arm_index),
            });
        };
        let channel = self.paired_wrapper(invocation, arm);
        announce(invocation.scheduled, &arm.name);

        let started_at = self.clock.now_rfc3339();
        let result = self.observe_sync(PhaseKind::RemoteExecution, || {
            self.syncer.run_remote_raw_with_env(
                invocation.resources.networking,
                &channel.command,
                self.env.as_ref(),
            )
        });
        let finished_at = self.clock.now_rfc3339();
        // Authentication happens once, before recording, so the manifest and
        // the return path cannot disagree about who ended the invocation.
        let wrapper = result
            .as_ref()
            .map_or(crate::sync::WrapperOutcome::WorkloadFinished, |output| {
                authenticated_outcome(output, &channel)
            });
        record_invocation(
            recorder,
            InvocationOutcome {
                arm,
                scheduled: invocation.scheduled,
                started_at: &started_at,
                finished_at: &finished_at,
                result: &result,
                wrapper,
            },
        );
        self.classify_invocation_result(
            invocation,
            recorder,
            InvocationExecution { result, wrapper },
        )
        .await
    }

    /// Classifies one invocation's result, tearing down on a stop or error.
    async fn classify_invocation_result(
        &self,
        invocation: &PairedInvocation<'_>,
        recorder: &mut RunRecorder<'_>,
        execution: InvocationExecution,
    ) -> Result<Option<i32>, RunError<B::Error>> {
        let InvocationExecution { result, wrapper } = execution;
        match result {
            Ok(output) if output.exit_code == Some(0) => Ok(None),
            Ok(output) => {
                match wrapper {
                    crate::sync::WrapperOutcome::WrapperFailed => {
                        let reason = crate::run::error::WRAPPER_FAILED_REASON;
                        let message = self
                            .destroy_with_note(
                                ComparisonTarget::new(
                                    invocation.resources.handle,
                                    invocation.resources.request.volume_id.as_deref(),
                                ),
                                &reason,
                                Some(&mut *recorder),
                            )
                            .await;
                        return Err(RunError::WrapperFailed {
                            message: format!("{reason}: {message}"),
                        });
                    }
                    crate::sync::WrapperOutcome::DeadlineExceeded => {
                        let message = self
                            .destroy_with_note(
                                ComparisonTarget::new(
                                    invocation.resources.handle,
                                    invocation.resources.request.volume_id.as_deref(),
                                ),
                                &"the declared lifetime expired during the invocation",
                                Some(&mut *recorder),
                            )
                            .await;
                        return Err(RunStop::Expired.into_error(message));
                    }
                    crate::sync::WrapperOutcome::WorkloadFinished => {}
                }
                Ok(Some(output.exit_code.unwrap_or(1)))
            }
            Err(err) => {
                let deadline_stop = matches!(&err, crate::sync::SyncError::DeadlineExceeded { .. });
                let message = self
                    .destroy_with_note(
                        ComparisonTarget::new(
                            invocation.resources.handle,
                            invocation.resources.request.volume_id.as_deref(),
                        ),
                        &err,
                        Some(&mut *recorder),
                    )
                    .await;
                if deadline_stop {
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

    /// Returns why the comparison should stop now, if it should.
    ///
    /// The orchestrator's gate owns cancellation and the configured deadline;
    /// the request's expiry is a fallback for a caller that built the
    /// orchestrator without a gate, so the schedule is bounded either way.
    pub(super) fn stop_now(&self, request: &InstanceRequest) -> Option<RunStop> {
        if let Some(stop) = self.gate.stop() {
            return Some(stop);
        }
        match request_deadline(request) {
            Ok(Some(deadline)) if Instant::now() >= deadline => Some(RunStop::Expired),
            // A clock that cannot be read fails closed: the alternative is a
            // comparison with no observed bound at all.
            Err(_) => Some(RunStop::Expired),
            Ok(_) => None,
        }
    }
}
