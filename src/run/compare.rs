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
    compare_invocation::InvocationExecution,
    compare_support::{
        ArmDestinations,
        InvocationOutcome,
        PairedInvocation,
        PairedResources,
        StopReport,
        announce,
        authenticated_outcome,
        earliest_deadline,
        record_invocation,
        record_stop_without_instance,
        validate_arm_destinations,
        validate_arms,
        validate_deadline_capability,
        validate_deadlines,
    },
    compare_teardown::ComparisonTarget,
    deadline::request_deadline,
};
use crate::{
    backend::{Backend, InstanceHandle, InstanceNetworking, InstanceRequest},
    bench::record::PhaseKind,
    provenance::StagedSource,
    sync::CommandRunner,
};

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
        self.validate_paired(spec, recorder)?;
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

    /// Checks the arm set, destinations and deadlines a comparison was given.
    ///
    /// Every rejection finishes the record before returning, so a rejected
    /// comparison leaves the failure manifest the accepted plan promises rather
    /// than an `incomplete` document.
    fn validate_paired(
        &self,
        spec: &PairedRequest<'_>,
        recorder: &mut RunRecorder<'_>,
    ) -> Result<(), RunError<B::Error>> {
        let names = spec
            .arms
            .iter()
            .map(|arm| arm.name.as_str())
            .collect::<Vec<_>>();
        let config = self.syncer.config();
        let validation = validate_arms(&names, spec.pairs)
            .and_then(|()| {
                validate_arm_destinations::<B::Error>(
                    ArmDestinations {
                        remote_path: camino::Utf8Path::new(&config.remote_path),
                        cache_mount: camino::Utf8Path::new(&config.volume_mount_path),
                    },
                    spec.request,
                    &names,
                )
            })
            .and_then(|()| {
                validate_deadlines(
                    self.syncer.command_deadline(),
                    self.comparison_deadline(spec.request),
                )
            })
            .and_then(|()| {
                let deadline = self.comparison_deadline(spec.request);
                validate_deadline_capability(self.syncer.supports_deadlines(), deadline)
            });
        if let Err(err) = validation {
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
        Ok(())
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
        recorder.record_created(
            &handle,
            |kind| self.backend.volume_type_name(kind),
            self.clock,
        );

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

        let readiness_deadline = self.comparison_deadline(request);
        let networking = match self.wait_for_readiness(&handle, readiness_deadline).await {
            Ok(networking) => networking,
            Err(err) => {
                // A readiness wait stopped at the declared lifetime is an
                // expiry even when its diagnostic is a bootstrap timeout.
                let stopped = self.stop_now(request).map_or(err, |stop| {
                    stop.into_error(stop.message("during readiness"))
                });
                return Err(self
                    .fail_after_teardown(
                        ComparisonTarget::new(&handle, request.volume_id.as_deref()),
                        stopped,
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
        recorder.record_host(&crate::sync::probe_host_with_env(
            &self.syncer,
            &networking,
            self.env.as_ref(),
        ));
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
            let deadline = self.comparison_deadline(spec.request);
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

    /// Returns the absolute deadline the comparison is bound by, if any.
    ///
    /// The gate owns cancellation and the configured deadline; the request's
    /// expiry also bounds the comparison. The earlier of the two is returned,
    /// so neither can let a workload or transfer outlive the other. Both the
    /// schedule and each arm transfer use this one value, so a transfer can
    /// never be admitted under a later bound than the one the schedule stops
    /// at.
    pub(super) fn comparison_deadline(&self, request: &InstanceRequest) -> Option<Instant> {
        earliest_deadline(
            self.gate.deadline(),
            request_deadline(request, self.clock).ok().flatten(),
        )
    }

    /// Returns why the comparison should stop now, if it should.
    ///
    /// The orchestrator's gate owns cancellation and the configured deadline;
    /// the request's expiry is also checked, so the schedule is bounded by
    /// whichever of the two is earlier. An unreadable clock fails closed as
    /// expired rather than removing the bound.
    pub(super) fn stop_now(&self, request: &InstanceRequest) -> Option<RunStop> {
        if let Some(stop) = self.gate.stop() {
            return Some(stop);
        }
        match request_deadline(request, self.clock) {
            Ok(Some(deadline)) if Instant::now() >= deadline => Some(RunStop::Expired),
            // A clock that cannot be read fails closed: the alternative is a
            // comparison with no observed bound at all.
            Err(_) => Some(RunStop::Expired),
            Ok(_) => None,
        }
    }
}
