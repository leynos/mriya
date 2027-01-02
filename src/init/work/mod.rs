//! The init work closure: helper creation, formatting, and its cleanup
//! composition.
//!
//! The steps live beside the shared provisioned scope so every resolved
//! outcome runs the ownership-aware cleanup exactly once, while the
//! orchestration entry points remain in the parent module.

use std::{fmt::Display, sync::Mutex};

use super::{
    InitError,
    InitOrchestrator,
    InitOutcome,
    InitWork,
    StepFailure,
    finish::{InitContext, finish_cancelled_after, finish_failure_after_volume},
    format::{format_failure_message, format_spawn_failure},
    helpers::format_command,
    teardown::{TeardownOutcome, TeardownScope, take_cleanup_outcome, take_completed},
};
use crate::{
    backend::{Backend, InstanceHandle, InstanceNetworking},
    bootstrap::BootstrapFailure,
    cancel::{Cancellation, until_cancelled},
    config_store::ConfigWriter,
    provisioned::{self, ProvisionedFailure, TeardownCause},
    sync::{CommandRunner, SyncError},
    volume::{VolumeBackend, VolumeHandle},
};

impl<B, R, W> InitOrchestrator<B, R, W>
where
    B: Backend + VolumeBackend,
    B::Error: Display + Send + Sync + std::error::Error + 'static,
    R: CommandRunner,
    W: ConfigWriter,
{
    /// Creates the helper instance, formats the volume, and tears the helper
    /// down through the shared provisioned scope.
    ///
    /// The scope borrows the helper for the work closure and consumes it for
    /// teardown, so every resolved outcome runs the ownership-aware cleanup
    /// exactly once. A failed work closure is composed with the cleanup
    /// outcome the teardown closure recorded; a successful work closure is
    /// promoted to `Retained` and cleaned up by the teardown policy.
    pub(super) async fn prepare_and_format(
        &self,
        context: &InitContext<'_>,
        volume: &VolumeHandle,
    ) -> Result<InitOutcome, InitError<B::Error>> {
        let InitContext {
            request,
            ledger,
            cancellation,
        } = *context;
        let mut instance_request = request.instance_request.clone();
        instance_request.volume_id = Some(volume.id.clone());
        // Caller-supplied user-data is never forwarded to the formatter helper;
        // only Mriya's own access payload may travel on this request.
        instance_request.cloud_init_user_data = request.helper_user_data.clone();

        let created = self.backend.create(&instance_request, ledger);
        let handle = match until_cancelled(created, cancellation).await {
            None => {
                // The helper-instance POST may have reached the provider. The
                // in-flight marker stays set, so a failed unknown-outcome write
                // is reported as a warning rather than losing the journal.
                ledger.mark_outcome_unknown_tolerant();
                return Err(self.finish_cancelled(context).await);
            }
            Some(Err(error)) => {
                // The helper create failed after the cache volume was
                // created, so cleanup must still run and the volume context
                // is preserved. The failure stays a provisioning failure; it
                // is not the volume-creation failure the earlier step reports.
                let outcome = self.cleanup(ledger, cancellation).await;
                return Err(finish_failure_after_volume(
                    context,
                    volume,
                    InitError::Provision(error),
                    outcome,
                ));
            }
            Some(Ok(handle)) => handle,
        };

        // The instance is billing from here, so its allocation is reported
        // before readiness checks. The cache line is the volume this run is
        // preparing, taken from the request rather than the boot record.
        if let Some(reporter) = self.reporter.as_deref() {
            reporter.instance_created(&handle, instance_request.volume_id.as_deref());
        }

        let teardown_outcome = Mutex::new(TeardownOutcome::default());
        let work = async |instance: &InstanceHandle| -> Result<(), StepFailure<B::Error>> {
            self.run_work(InitWork {
                handle: instance,
                volume,
                ledger,
                cancellation,
            })
            .await
        };
        let teardown = async |_instance: InstanceHandle, cause: TeardownCause| {
            self.tear_down(TeardownScope { context, volume }, cause, &teardown_outcome)
                .await
        };

        match provisioned::with_provisioned(handle, work, teardown).await {
            Ok(()) => take_completed(&teardown_outcome),
            Err(ProvisionedFailure::WorkFailed { error, .. }) => {
                let outcome = take_cleanup_outcome(&teardown_outcome);
                match error {
                    StepFailure::Cancelled => Err(finish_cancelled_after(context, outcome)),
                    StepFailure::Error(primary) => Err(finish_failure_after_volume(
                        context, volume, primary, outcome,
                    )),
                }
            }
            Err(ProvisionedFailure::TeardownFailed { error, .. }) => Err(error),
        }
    }

    /// Waits for readiness, records the formatting transition, and formats the
    /// volume.
    ///
    /// Readiness is the first step inside the work closure, so a later step
    /// cannot run against a helper whose SSH connection is not authenticated.
    async fn run_work(&self, work: InitWork<'_>) -> Result<(), StepFailure<B::Error>> {
        let InitWork {
            handle,
            volume,
            ledger,
            cancellation,
        } = work;
        let networking = self.wait_for_ready(handle, cancellation).await?;
        if cancellation.is_cancelled() {
            return Err(StepFailure::Cancelled);
        }

        // Persist the formatting transition before mkfs starts: a crash after
        // this point must make recovery preserve the volume, because it may
        // already hold the user's data. The marker names the cache volume, so
        // recovery promotes this one rather than inferring it from entry order.
        if let Err(error) = ledger.mark_format_pending(&volume.id) {
            return Err(StepFailure::Error(InitError::Ledger(format!(
                "the format transition could not be recorded: {message}",
                message = error.message
            ))));
        }

        match self.format_volume(&networking, &volume.id) {
            Ok(()) => Ok(()),
            // A signal kills the format child, so a non-zero status is an
            // interruption rather than a formatting defect. The format marker
            // is still set, so the failure teardown promotes the volume to
            // `Retained`: mkfs may have written a filesystem before it died.
            Err(_) if cancellation.is_cancelled() => Err(StepFailure::Cancelled),
            Err(error) => {
                // Only a failure that proves the SSH child never started lets
                // cleanup delete the volume. A non-zero exit or a transport
                // failure can follow a started `mkfs`, so the marker stays and
                // the failure teardown preserves the possibly formatted
                // volume. If the clear cannot be written the journal keeps the
                // marker, which is the safe direction.
                if proves_mkfs_not_started(&error) {
                    let _cleared = ledger.clear_format_pending();
                }
                Err(StepFailure::Error(error))
            }
        }
    }

    /// Waits for the helper to accept authenticated SSH.
    pub(super) async fn wait_for_ready(
        &self,
        handle: &InstanceHandle,
        cancellation: &Cancellation,
    ) -> Result<InstanceNetworking, StepFailure<B::Error>> {
        let readiness = crate::bootstrap::wait_for_readiness(
            crate::bootstrap::BootstrapInputs {
                backend: &self.backend,
                syncer: &self.syncer,
                handle,
                readiness: self.access_readiness,
            },
            self.env.as_ref(),
        );
        match until_cancelled(readiness, cancellation).await {
            None => Err(StepFailure::Cancelled),
            Some(Ok(networking)) => Ok(networking),
            Some(Err(stop)) => Err(StepFailure::Error(match stop.failure {
                BootstrapFailure::Backend(source) => InitError::Wait {
                    message: stop.message,
                    source,
                },
                BootstrapFailure::BackendTimeout => InitError::BootstrapTimeout {
                    message: stop.message,
                },
                BootstrapFailure::Authentication(source) => InitError::SshReadiness {
                    message: stop.message,
                    source,
                },
            })),
        }
    }

    /// Formats the volume on the helper instance, failing when the command
    /// cannot be run or exits with anything other than 0.
    pub(super) fn format_volume(
        &self,
        networking: &InstanceNetworking,
        volume_id: &str,
    ) -> Result<(), InitError<B::Error>> {
        let device = self.backend.device_ref(volume_id);
        let output = self
            .syncer
            .run_remote_raw_with_env(networking, &format_command(&device), self.env.as_ref())
            .map_err(|err| {
                let failure = format_spawn_failure(err);
                InitError::Format {
                    message: failure.message,
                    source: failure.source,
                }
            })?;

        if output.exit_code == Some(0) {
            return Ok(());
        }

        Err(InitError::Format {
            message: format_failure_message(&output),
            source: None,
        })
    }
}

/// Reports whether `error` proves the remote formatter never started.
///
/// Only failures raised before the SSH command is spawned are proof: the
/// command could not be built or started, so no remote `mkfs` ran. Every other
/// failure may have happened after the remote shell started, leaving a
/// filesystem on the volume.
const fn proves_mkfs_not_started<BackendError>(error: &InitError<BackendError>) -> bool
where
    BackendError: std::error::Error + 'static,
{
    matches!(
        error,
        InitError::Format {
            source: Some(SyncError::Spawn { .. } | SyncError::HomeUnavailable { .. }),
            ..
        }
    )
}

#[cfg(test)]
mod tests;
