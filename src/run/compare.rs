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
    provenance::{SourceEnvironment, StagedSource, now_rfc3339},
    sync::CommandRunner,
};

/// One invocation's raw result and the wrapper channel that produced it.
struct InvocationExecution<'a> {
    /// What the runner returned.
    result: Result<crate::sync::RemoteCommandOutput, crate::sync::SyncError>,
    /// The wrapper channel the command was built with.
    channel: &'a crate::sync::WrapperChannel,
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
            request: spec.request,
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

        // A signal between the create response and readiness must stop the
        // comparison before it waits on a guest that may never be ready.
        if let Some(stop) = self.stop_now(request) {
            let message = self
                .destroy_with_note(
                    &handle,
                    &stop.message("after provisioning"),
                    Some(&mut *recorder),
                )
                .await;
            return Err(stop.into_error(message));
        }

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
        recorder.record_ready();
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

        let started_at = now_rfc3339();
        let result = self.observe_sync(PhaseKind::RemoteExecution, || {
            self.syncer
                .run_remote_raw(invocation.resources.networking, &channel.command)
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
        self.classify_invocation_result(
            invocation,
            recorder,
            InvocationExecution {
                result,
                channel: &channel,
            },
        )
        .await
    }

    /// Builds the wrapper channel for one arm invocation.
    ///
    /// When the syncer already applies the command deadline, its wrapper is
    /// the one that classifies the result; otherwise compare wraps the arm
    /// command itself and keeps the channel for classification.
    fn paired_wrapper(
        &self,
        invocation: &PairedInvocation<'_>,
        arm: &PairedArm,
    ) -> crate::sync::WrapperChannel {
        let command = self.paired_command(invocation, arm);
        match (self.syncer.has_command_deadline(), invocation.deadline) {
            (false, Some(deadline)) => crate::sync::wrapper_channel(&command, deadline),
            _ => crate::sync::unbounded_channel(&command),
        }
    }

    /// Builds the arm command for one invocation.
    fn paired_command(&self, invocation: &PairedInvocation<'_>, arm: &PairedArm) -> String {
        let config = self.syncer.config();
        let remote_path = Utf8PathBuf::from(&config.remote_path);
        let arm_dir = remote_path.join(&arm.name);
        let target_dir = Utf8PathBuf::from(&config.volume_mount_path)
            .join("target")
            .join(&arm.name);
        let environment = SourceEnvironment::from_identity(arm.source.identity());
        crate::sync::build_arm_command(
            config,
            crate::sync::ArmCommand {
                arm_dir: &arm_dir,
                target_dir: &target_dir,
                environment: Some(&environment),
                remote_command: invocation.remote_command,
            },
        )
    }

    /// Classifies one invocation's result, tearing down on a stop or error.
    async fn classify_invocation_result(
        &self,
        invocation: &PairedInvocation<'_>,
        recorder: &mut RunRecorder<'_>,
        execution: InvocationExecution<'_>,
    ) -> Result<Option<i32>, RunError<B::Error>> {
        let InvocationExecution { result, channel } = execution;
        match result {
            Ok(output) if output.exit_code == Some(0) => Ok(None),
            Ok(output) => {
                if output.wrapper == crate::sync::WrapperOutcome::WrapperFailed {
                    let reason = format!(
                        "the guest deadline wrapper failed with status {:?}",
                        output.exit_code
                    );
                    let message = self
                        .destroy_with_note(
                            invocation.resources.handle,
                            &reason,
                            Some(&mut *recorder),
                        )
                        .await;
                    return Err(RunError::WrapperFailed { message });
                }
                // The wrapper reports its own sentinel status and a stderr
                // marker when `timeout` stopped the workload, so a workload
                // that exits with the same number is still a command failure.
                // TERM is sent a few seconds before the absolute deadline, so
                // the clock alone cannot make this distinction.
                let stopped_at_deadline = output.wrapper
                    == crate::sync::WrapperOutcome::DeadlineExceeded
                    || channel.classify(crate::sync::CommandResult {
                        code: output.exit_code,
                        stderr: &output.stderr,
                    }) == crate::sync::WrapperOutcome::DeadlineExceeded;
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

    /// Returns why the comparison should stop now, if it should.
    ///
    /// The orchestrator's gate owns cancellation and the configured deadline;
    /// the request's expiry is a fallback for a caller that built the
    /// orchestrator without a gate, so the schedule is bounded either way.
    pub(super) fn stop_now(&self, request: &InstanceRequest) -> Option<RunStop> {
        if let Some(stop) = self.gate.stop() {
            return Some(stop);
        }
        request_deadline(request)
            .filter(|deadline| Instant::now() >= *deadline)
            .map(|_| RunStop::Expired)
    }
}
