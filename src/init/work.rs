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
    take_cleanup_outcome,
    take_completed,
    teardown::{TeardownOutcome, TeardownScope},
};
use crate::{
    backend::{Backend, InstanceHandle},
    cancel::until_cancelled,
    config_store::ConfigWriter,
    provisioned::{self, ProvisionedFailure, TeardownCause},
    sync::CommandRunner,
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
        instance_request.cloud_init_user_data = None;

        let created = self.backend.create(&instance_request, ledger);
        let handle = match until_cancelled(created, cancellation).await {
            None => {
                // The helper-instance POST may have reached the provider.
                ledger.mark_outcome_unknown();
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
        // already hold the user's data.
        if let Err(error) = ledger.mark_format_pending() {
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
                // A failed format leaves the volume unformatted; clearing the
                // marker lets failure cleanup delete it. If the clear cannot
                // be written the journal keeps the marker and recovery
                // preserves the volume instead, which is the safe direction.
                let _cleared = ledger.clear_format_pending();
                Err(StepFailure::Error(error))
            }
        }
    }
}
