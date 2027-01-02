//! Preparing the instance and both arms before the comparison schedule.
//!
//! Kept apart from the schedule so allocation, cache mounting, arm-target
//! creation and the two exact transfers read as one preparation sequence.
//! Destination validation and arm-target classification run here so a guest
//! symlink or a wrapper failure stops preparation before any transfer.

use camino::Utf8PathBuf;

use super::{
    PairedArm,
    RunError,
    RunOrchestrator,
    RunRecorder,
    RunStop,
    compare_support::{PairedInvocation, PairedResources},
    compare_teardown::ComparisonTarget,
};
use crate::{
    backend::{Backend, InstanceNetworking, InstanceRequest},
    bench::record::PhaseKind,
    provenance::SourceEnvironment,
    sync::{CommandRunner, SyncConfig},
};

impl<B, R> RunOrchestrator<B, R>
where
    B: Backend + crate::volume::VolumeBackend,
    B::Error: std::fmt::Display + Send + Sync + std::error::Error + 'static,
    R: CommandRunner,
{
    /// Mounts the cache, prepares arm directories, transfers both arms and
    /// waits for cloud-init.
    pub(super) async fn prepare_paired(
        &self,
        request: &InstanceRequest,
        resources: &PairedResources<'_>,
        recorder: &mut RunRecorder<'_>,
    ) -> Result<(), RunError<B::Error>> {
        self.check_paired_gate(resources, recorder, "before mounting the cache")
            .await?;
        let destination_check = self.validate_comparison_destinations(resources, request);
        self.or_fail_paired(resources, recorder, destination_check)
            .await?;
        self.or_fail_paired(
            resources,
            recorder,
            self.mount_volume_if_needed(resources.networking, request),
        )
        .await?;
        // Mounting the cache can change how a guest symlink resolves, so
        // revalidate before arm targets or transfers can touch the cache.
        let post_mount_check = self.validate_comparison_destinations(resources, request);
        self.or_fail_paired(resources, recorder, post_mount_check)
            .await?;
        self.check_paired_gate(resources, recorder, "before preparing arm targets")
            .await?;
        self.prepare_targets_or_destroy(resources, recorder).await?;
        self.transfer_and_wait(request, resources, recorder).await
    }

    /// Transfers both arms and waits for cloud-init.
    ///
    /// Split from [`RunOrchestrator::prepare_paired`] so the gate-checked
    /// phases read as two short sequences rather than one long one.
    async fn transfer_and_wait(
        &self,
        request: &InstanceRequest,
        resources: &PairedResources<'_>,
        recorder: &mut RunRecorder<'_>,
    ) -> Result<(), RunError<B::Error>> {
        self.check_paired_gate(resources, recorder, "before transferring the arms")
            .await?;
        self.sync_paired_arms(resources, recorder).await?;
        self.check_paired_gate(resources, recorder, "before the cloud-init wait")
            .await?;
        self.or_fail_paired(
            resources,
            recorder,
            self.wait_for_paired_cloud_init(request, resources.networking)
                .await,
        )
        .await
    }

    /// Tears down before returning `result`'s failure, or passes success on.
    async fn or_fail_paired(
        &self,
        resources: &PairedResources<'_>,
        recorder: &mut RunRecorder<'_>,
        result: Result<(), RunError<B::Error>>,
    ) -> Result<(), RunError<B::Error>> {
        match result {
            Ok(()) => Ok(()),
            Err(err) => Err(self.fail_paired(resources, err, recorder).await),
        }
    }

    /// Tears the instance down after a failed preparation step.
    ///
    /// Every resolved preparation failure passes through here, so an instance
    /// created for a comparison cannot be left billing when a mount or the
    /// cloud-init wait fails.
    async fn fail_paired(
        &self,
        resources: &PairedResources<'_>,
        error: RunError<B::Error>,
        recorder: &mut RunRecorder<'_>,
    ) -> RunError<B::Error> {
        self.fail_after_teardown(
            ComparisonTarget::new(resources.ledger),
            error,
            Some(recorder),
        )
        .await
    }

    /// Creates the per-arm target directories, destroying on failure.
    async fn prepare_targets_or_destroy(
        &self,
        resources: &PairedResources<'_>,
        recorder: &mut RunRecorder<'_>,
    ) -> Result<(), RunError<B::Error>> {
        let result = self.prepare_arm_targets(resources);
        self.or_fail_paired(resources, recorder, result).await
    }

    /// Waits for cloud-init only when the request supplied user-data.
    async fn wait_for_paired_cloud_init(
        &self,
        request: &InstanceRequest,
        networking: &InstanceNetworking,
    ) -> Result<(), RunError<B::Error>> {
        if request.cloud_init_user_data.is_some() {
            // The comparison checks its gate at each boundary as well as inside
            // the poll, so a signal during the wait stops it promptly.
            let cancellation = self.scratch_cancellation();
            match self.wait_for_cloud_init(networking, &cancellation).await {
                Ok(()) => {}
                Err(super::StepFailure::Error(error)) => return Err(error),
                Err(
                    super::StepFailure::Cancelled | super::StepFailure::CancelledWithPrimary(_),
                ) => {
                    return Err(RunStop::Interrupted
                        .into_error(String::from("interrupted during the cloud-init wait")));
                }
            }
        }
        Ok(())
    }

    /// Stops a comparison whose gate has fired, tearing the instance down.
    ///
    /// Checking at each boundary is what keeps a signal during one preparation
    /// step from letting the next one start before teardown.
    async fn check_paired_gate(
        &self,
        resources: &PairedResources<'_>,
        recorder: &mut RunRecorder<'_>,
        stage: &str,
    ) -> Result<(), RunError<B::Error>> {
        let Some(stop) = self.stop_now(resources.deadline) else {
            return Ok(());
        };
        let stop_message = stop.message(stage);
        let message = self
            .destroy_with_note(
                ComparisonTarget::new(resources.ledger),
                &stop_message,
                Some(&mut *recorder),
            )
            .await;
        Err(stop.into_error(message))
    }

    /// Transfers each arm once into its own remote directory.
    async fn sync_paired_arms(
        &self,
        resources: &PairedResources<'_>,
        recorder: &mut RunRecorder<'_>,
    ) -> Result<(), RunError<B::Error>> {
        let remote_path = Utf8PathBuf::from(&self.syncer.config().remote_path);
        if let Err(err) = self.syncer.ensure_remote_directory_with_env(
            resources.networking,
            &remote_path,
            self.env.as_ref(),
        ) {
            let message = self
                .destroy_with_note(
                    ComparisonTarget::new(resources.ledger),
                    &err,
                    Some(&mut *recorder),
                )
                .await;
            return Err(RunError::Sync {
                message,
                source: err,
            });
        }
        for (index, arm) in resources.arms.iter().enumerate() {
            // Checked after the remote directory exists and between transfers,
            // so a signal during either step stops the next one.
            self.check_paired_gate(resources, recorder, "before an arm transfer")
                .await?;
            let destination = self
                .syncer
                .arm_destination_for(resources.networking, &arm.name);
            // Each transfer is bounded by the comparison's own deadline, so a
            // transfer that starts just before the limit cannot run on into
            // teardown after the declared lifetime has ended. A comparison
            // without a deadline transfers unbounded, as it always did.
            let bound = resources.deadline;
            let synced = self.observe_sync(PhaseKind::Sync, || {
                self.transfer_arm(arm, &destination, bound)
            });
            if let Err(err) = synced {
                let message = self
                    .destroy_with_note(
                        ComparisonTarget::new(resources.ledger),
                        &err,
                        Some(&mut *recorder),
                    )
                    .await;
                return Err(RunError::Sync {
                    message,
                    source: err,
                });
            }
            if index + 1 == resources.arms.len() {
                recorder.record_synced(self.clock.as_ref());
            }
        }
        Ok(())
    }

    /// Transfers one arm, bounded by `bound` when the comparison set one.
    ///
    /// A comparison without a declared lifetime transfers unbounded, as it
    /// always did; one with a lifetime passes the bound to the runner so a
    /// transfer cannot outlive it.
    fn transfer_arm(
        &self,
        arm: &PairedArm,
        destination: &crate::sync::SyncDestination,
        bound: Option<std::time::Instant>,
    ) -> Result<(), crate::sync::SyncError> {
        let Some(deadline) = bound else {
            return self.syncer.sync_exact_with_env(
                arm.source.root(),
                destination,
                self.env.as_ref(),
            );
        };
        self.syncer.sync_staged_until(
            crate::sync::StagedTransfer {
                source: arm.source.root(),
                destination,
                deadline,
            },
            self.env.as_ref(),
        )
    }

    /// Creates the per-arm Cargo target directories when cache routing is on.
    ///
    /// The guest command belongs to the sync adapter; this method only
    /// decides to run it and forwards the environment the run uses. The
    /// command itself tolerates a failed directory creation, but an SSH
    /// failure, a non-zero SSH exit, a wrapper failure or a wrapper deadline
    /// stop is classified and propagated so preparation cannot continue.
    fn prepare_arm_targets(
        &self,
        resources: &PairedResources<'_>,
    ) -> Result<(), RunError<B::Error>> {
        let config: &SyncConfig = self.syncer.config();
        let names = resources
            .arms
            .iter()
            .map(|arm| arm.name.as_str())
            .collect::<Vec<_>>();
        let Some(command) = crate::sync::arm_targets_command(config, &names) else {
            return Ok(());
        };
        let output = self
            .syncer
            .run_remote_raw_with_env(resources.networking, &command, self.env.as_ref())
            .map_err(classify_arm_targets_failure)?;
        classify_arm_targets_output(output, config.ssh_bin.as_str())
    }
    /// Builds the wrapper channel for one arm invocation.
    ///
    /// When the syncer already applies the command deadline, its wrapper is
    /// the one that classifies the result; otherwise compare wraps the arm
    /// command itself and keeps the channel for classification.
    pub(super) fn paired_wrapper(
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
    pub(super) fn paired_command(
        &self,
        invocation: &PairedInvocation<'_>,
        arm: &PairedArm,
    ) -> String {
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
}

/// Classifies an SSH call that failed before producing output.
fn classify_arm_targets_failure<E>(err: crate::sync::SyncError) -> RunError<E>
where
    E: std::error::Error + 'static,
{
    if matches!(&err, crate::sync::SyncError::DeadlineExceeded { .. }) {
        RunStop::Expired.into_error(err.to_string())
    } else {
        RunError::Remote {
            message: err.to_string(),
            source: err,
        }
    }
}

/// Classifies the completed arm-target SSH call.
fn classify_arm_targets_output<E>(
    output: crate::sync::RemoteCommandOutput,
    program: &str,
) -> Result<(), RunError<E>>
where
    E: std::error::Error + 'static,
{
    match output.wrapper {
        crate::sync::WrapperOutcome::DeadlineExceeded => Err(RunStop::Expired.into_error(
            String::from("the declared lifetime expired while preparing arm targets"),
        )),
        crate::sync::WrapperOutcome::WrapperFailed => Err(RunError::WrapperFailed {
            message: String::from("the guest deadline wrapper could not prepare the arm targets"),
        }),
        crate::sync::WrapperOutcome::WorkloadFinished if output.exit_code == Some(0) => Ok(()),
        crate::sync::WrapperOutcome::WorkloadFinished => {
            let status_text = output
                .exit_code
                .map_or_else(|| String::from("unknown"), |code| code.to_string());
            let source = crate::sync::SyncError::CommandFailure {
                program: program.to_owned(),
                status: output.exit_code,
                status_text,
                stderr: output.stderr,
            };
            Err(RunError::Remote {
                message: source.to_string(),
                source,
            })
        }
    }
}
