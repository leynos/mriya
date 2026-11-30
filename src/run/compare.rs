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
use shell_escape::unix::escape;

pub use super::compare_support::PairedRequest;
use super::{
    PairedArmSchedule,
    RunError,
    RunOrchestrator,
    RunRecorder,
    RunStop,
    VolumePhase,
    compare_support::{
        PairedInvocation,
        PairedResources,
        StopReport,
        announce,
        record_stop_without_instance,
        request_deadline,
        validate_arms,
    },
    probe_host,
};
use crate::{
    backend::{Backend, InstanceHandle, InstanceNetworking, InstanceRequest},
    bench::record::PhaseKind,
    provenance::{InvocationRecord, RunStatus, SourceEnvironment, StagedSource, now_rfc3339},
    sync::{CommandRunner, SyncConfig},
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
        validate_arms(spec.arms)?;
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
                recorder.finish(err.status(), None, Some(err.to_string()));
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
            recorder.finish(RunStatus::Failed, None, Some(err.to_string()));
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
        recorder.record_host(&probe_host(&self.syncer, &networking));
        Ok((handle, networking))
    }

    /// Mounts the cache, prepares arm directories, transfers both arms and
    /// waits for cloud-init.
    async fn prepare_paired(
        &self,
        request: &InstanceRequest,
        resources: &PairedResources<'_>,
        recorder: &mut RunRecorder<'_>,
    ) -> Result<(), RunError<B::Error>> {
        let volume = VolumePhase {
            handle: resources.handle,
            networking: resources.networking,
            request,
        };
        self.mount_volume_if_needed(&volume, Some(&mut *recorder))
            .await?;
        self.prepare_arm_targets(resources)
            .map_err(|err| RunError::Sync {
                message: err.to_string(),
                source: err,
            })?;
        self.sync_paired_arms(resources, recorder).await?;
        if request.cloud_init_user_data.is_some() {
            self.wait_for_cloud_init(&volume, Some(&mut *recorder))
                .await?;
        }
        Ok(())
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
            let invocation = PairedInvocation {
                resources: *resources,
                remote_command: spec.remote_command,
                scheduled,
            };
            match self.run_paired_invocation(&invocation, recorder).await {
                Ok(Some(exit_code)) => {
                    return self
                        .finish_command_failure(resources, recorder, exit_code)
                        .await;
                }
                Ok(None) => {}
                Err(err) => return Err(err),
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
        announce(invocation.scheduled, &arm.name);

        let started_at = now_rfc3339();
        let result = self.observe_sync(PhaseKind::RemoteExecution, || {
            self.syncer
                .run_remote_raw(invocation.resources.networking, &command)
        });
        let finished_at = now_rfc3339();
        let exit_code = result.as_ref().ok().and_then(|output| output.exit_code);
        let error = result.as_ref().err().map(ToString::to_string);
        recorder.record_invocation(InvocationRecord {
            arm: Some(arm.name.clone()),
            round: Some(invocation.scheduled.round),
            position: Some(invocation.scheduled.position),
            command: recorder.command().to_vec(),
            started_at,
            finished_at,
            exit_code,
            error,
        });

        match result {
            Ok(output) if output.exit_code == Some(0) => Ok(None),
            Ok(output) => Ok(Some(output.exit_code.unwrap_or(1))),
            Err(err) => {
                let message = self
                    .destroy_with_note(invocation.resources.handle, &err, Some(&mut *recorder))
                    .await;
                Err(RunError::Remote {
                    message,
                    source: err,
                })
            }
        }
    }

    /// Transfers each arm once into its own remote directory.
    async fn sync_paired_arms(
        &self,
        resources: &PairedResources<'_>,
        recorder: &mut RunRecorder<'_>,
    ) -> Result<(), RunError<B::Error>> {
        for arm in resources.arms {
            let destination = self
                .syncer
                .arm_destination_for(resources.networking, &arm.name);
            let synced = self.observe_sync(PhaseKind::Sync, || {
                self.syncer.sync_exact(arm.source.root(), &destination)
            });
            if let Err(err) = synced {
                let message = self
                    .destroy_with_note(resources.handle, &err, Some(&mut *recorder))
                    .await;
                return Err(RunError::Sync {
                    message,
                    source: err,
                });
            }
        }
        Ok(())
    }

    /// Creates the per-arm Cargo target directories when cache routing is on.
    ///
    /// The directories live under a root-owned mount, so they are created with
    /// `sudo` and the failure is tolerated the same way the shared cache
    /// subdirectories are.
    fn prepare_arm_targets(
        &self,
        resources: &PairedResources<'_>,
    ) -> Result<(), crate::sync::SyncError> {
        let config: &SyncConfig = self.syncer.config();
        if !config.route_build_caches {
            return Ok(());
        }
        let mount = escape(config.volume_mount_path.as_str().into());
        let targets = resources
            .arms
            .iter()
            .map(|arm| {
                let path = Utf8PathBuf::from(&config.volume_mount_path)
                    .join("target")
                    .join(&arm.name);
                escape(path.as_str().into()).into_owned()
            })
            .collect::<Vec<_>>()
            .join(" ");
        let command = format!(
            "if mountpoint -q {mount} 2>/dev/null; then sudo mkdir -p {targets} 2>/dev/null || true; fi"
        );
        self.syncer
            .run_remote_raw(resources.networking, &command)
            .map(|_| ())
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
        self.teardown_after_schedule(resources.handle.clone(), recorder)
            .await?;
        recorder.finish(RunStatus::CommandFailed, Some(exit_code), None);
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
                recorder.finish(RunStatus::Failed, None, Some(err.to_string()));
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
