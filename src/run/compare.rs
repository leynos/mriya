//! Paired comparison of two sources on one instance.
//!
//! A paired comparison needs both arms to run on the same host, alternately,
//! so hardware differences are not mistaken for a code difference. This module
//! provisions one instance, transfers each arm once into its own directory, and
//! then runs an A/B, B/A, A/B ... schedule. Each invocation is recorded with its
//! round, arm, position and exit code; the first non-zero exit stops the
//! comparison and the instance is always torn down.

use std::time::Instant;

use camino::Utf8PathBuf;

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
        record_invocation,
        record_stop_without_instance,
        request_deadline,
        validate_arms,
    },
    probe_host,
};
use crate::{
    backend::{Backend, InstanceHandle, InstanceNetworking, InstanceRequest},
    bench::record::PhaseKind,
    provenance::{RunStatus, SourceEnvironment, StagedSource, now_rfc3339},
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
    B: Backend,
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
        if let Some(stop) = self.stop_now(spec.request) {
            return Ok(record_stop_without_instance(
                recorder,
                StopReport {
                    stop,
                    stage: "before provisioning",
                },
            ));
        }

        let (handle, networking) = match self.create_paired_instance(spec.request, recorder).await {
            Ok(created) => created,
            Err(err) => {
                recorder.finish(err.status(), None, Some(err.manifest_message()));
                return Err(err);
            }
        };
        let resources = PairedResources {
            handle: &handle,
            networking: &networking,
            arms: spec.arms,
        };
        if let Err(err) = self
            .prepare_paired(spec.request, &resources, recorder)
            .await
        {
            recorder.finish(err.status(), None, Some(err.manifest_message()));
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
        recorder.record_created(&handle);

        let networking = self
            .wait_for_ready_or_destroy(&handle, Some(&mut *recorder))
            .await?;
        if let Some(stop) = self.stop_now(request) {
            let message = self
                .destroy_with_note(
                    &handle,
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
                .or_else(|| request_deadline(spec.request));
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
                    recorder.finish(err.status(), None, Some(err.manifest_message()));
                    return Err(err);
                }
            }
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
        let bounded = self.paired_command(invocation, arm);
        announce(invocation.scheduled, &arm.name);

        let started_at = now_rfc3339();
        let result = self.observe_sync(PhaseKind::RemoteExecution, || {
            self.syncer
                .run_remote_raw(invocation.resources.networking, &bounded)
        });
        let finished_at = now_rfc3339();
        record_invocation(
            recorder,
            InvocationOutcome {
                arm,
                scheduled: invocation.scheduled,
                started_at: &started_at,
                finished_at: &finished_at,
                result: &result,
            },
        );
        self.classify_invocation_result(invocation, recorder, result)
            .await
    }

    /// Builds the bounded command for one arm.
    fn paired_command(&self, invocation: &PairedInvocation<'_>, arm: &PairedArm) -> String {
        let config = self.syncer.config();
        let remote_path = Utf8PathBuf::from(&config.remote_path);
        let arm_dir = remote_path.join(&arm.name);
        let target_dir = Utf8PathBuf::from(&config.volume_mount_path)
            .join("target")
            .join(&arm.name);
        let environment = SourceEnvironment::from_identity(arm.source.identity());
        let command = crate::sync::build_arm_command(
            config,
            crate::sync::ArmCommand {
                arm_dir: &arm_dir,
                target_dir: &target_dir,
                environment: Some(&environment),
                remote_command: invocation.remote_command,
            },
        );
        if self.syncer.has_command_deadline() {
            command
        } else if let Some(deadline) = invocation.deadline {
            crate::sync::bounded_command(&command, deadline)
        } else {
            command
        }
    }

    /// Classifies one invocation's result, tearing down on a stop or error.
    async fn classify_invocation_result(
        &self,
        invocation: &PairedInvocation<'_>,
        recorder: &mut RunRecorder<'_>,
        result: Result<crate::sync::RemoteCommandOutput, crate::sync::SyncError>,
    ) -> Result<Option<i32>, RunError<B::Error>> {
        match result {
            Ok(output) if output.exit_code == Some(0) => Ok(None),
            Ok(output) => {
                let stopped_at_deadline = output.exit_code == Some(124)
                    && invocation
                        .deadline
                        .is_some_and(|deadline| Instant::now() >= deadline);
                if stopped_at_deadline {
                    let message = self
                        .destroy_with_note(
                            invocation.resources.handle,
                            &"the declared lifetime expired during the invocation",
                            Some(&mut *recorder),
                        )
                        .await;
                    return Err(RunStop::Expired.into_error(message));
                }
                Ok(Some(output.exit_code.unwrap_or(1)))
            }
            Err(err) => {
                let deadline_stop = matches!(&err, crate::sync::SyncError::DeadlineExceeded { .. });
                let message = self
                    .destroy_with_note(invocation.resources.handle, &err, Some(&mut *recorder))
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

    /// Tears the instance down and records a stop.
    async fn record_stop_with_teardown(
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
    async fn finish_command_failure(
        &self,
        resources: &PairedResources<'_>,
        recorder: &mut RunRecorder<'_>,
        exit_code: i32,
    ) -> Result<PairedOutcome, RunError<B::Error>> {
        match self.teardown_observed(resources.handle.clone()).await {
            Ok(()) => {
                recorder.record_teardown(true, None);
                recorder.finish(RunStatus::CommandFailed, Some(exit_code), None);
            }
            Err(err) => {
                recorder.record_teardown(false, Some(err.to_string()));
                recorder.finish(
                    RunStatus::CommandFailed,
                    Some(exit_code),
                    Some(err.to_string()),
                );
            }
        }
        Ok(PairedOutcome { exit_code })
    }

    /// Tears down after every invocation succeeded and records completion.
    async fn finish_comparison(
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

    /// Returns why the comparison should stop now, if it should.
    ///
    /// The orchestrator's gate owns cancellation and the configured deadline;
    /// the request's expiry is a fallback for a caller that built the
    /// orchestrator without a gate, so the schedule is bounded either way.
    fn stop_now(&self, request: &InstanceRequest) -> Option<RunStop> {
        if let Some(stop) = self.gate.stop() {
            return Some(stop);
        }
        request_deadline(request)
            .filter(|deadline| Instant::now() >= *deadline)
            .map(|_| RunStop::Expired)
    }
}
