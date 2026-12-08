//! The Scaleway adapter's implementation of the `Backend` and `VolumeBackend`
//! ports.
//!
//! Kept apart from the adapter's construction and request-building helpers so
//! the port implementation reads as one lifecycle: create, wait, destroy, plus
//! the two volume operations. Observation events are emitted around the calls
//! that have provider consequences.

use super::{ScalewayBackend, ScalewayBackendError};
use crate::{
    backend::{Backend, BackendFuture, InstanceHandle, InstanceNetworking, InstanceRequest},
    boot_volume::BootVolumePlan,
    cleanup::{CleanupFailure, CleanupReport},
    ownership::{Disposition, PendingCreate, ResourceLedger, ResourceRef},
    scaleway::lifecycle::{
        CreatedInstance,
        CreatedServer,
        ResolvedBoot,
        ShutdownOutcome,
        records::record_created_server,
    },
    volume::{VolumeBackend, VolumeHandle, VolumeRequest},
};

impl ScalewayBackend {
    /// Creates and finishes an instance from an already resolved boot plan.
    ///
    /// This is the part of [`Backend::create`] that follows catalogue and
    /// image resolution, kept separate so a loopback test can drive the
    /// lifecycle order without the SDK's image lookup.
    ///
    /// The steps run in an order that keeps cleanup safe. The provider creates
    /// the server powered off. When user-data is configured it is uploaded
    /// before the cache volume is attached, so a failure can delete a server
    /// that holds nothing persistent. Attachment follows, and power-on is
    /// last.
    ///
    /// # Errors
    ///
    /// Returns the failure of the first step that fails. A user-data failure
    /// is rolled back by destroying the server; the original error is returned
    /// when that succeeds, or a combined rollback error when it does not.
    ///
    /// # Examples
    ///
    /// ```ignore
    /// // A stopped server is uploaded, attached, powered on, and returned.
    /// let handle = backend.create_with_resolved_image(&request, &resolved).await?;
    /// assert_eq!(handle.id, "srv-1");
    ///
    /// // A running server cannot take user-data before boot, so it is rolled back.
    /// let err = backend
    ///     .create_with_resolved_image(&request, &resolved)
    ///     .await
    ///     .unwrap_err();
    /// assert!(matches!(err, ScalewayBackendError::UserDataFailed { .. }));
    /// ```
    pub(in crate::scaleway) async fn create_with_resolved_image(
        &self,
        request: &InstanceRequest,
        resolved: &ResolvedBoot,
        ledger: &ResourceLedger,
    ) -> Result<InstanceHandle, ScalewayBackendError> {
        let server = self
            .create_instance_stopped_observed(request, resolved, ledger)
            .await?;

        // The server is billing from this point, so record it before any step
        // that can fail. The in-flight marker is dropped only once the create's
        // resources are durable.
        record_created_server(&server, ledger).map_err(|error| ScalewayBackendError::Journal {
            message: error.to_string(),
        })?;
        settle_create(ledger);

        let handle = InstanceHandle {
            id: server.id.clone(),
            zone: request.zone.clone(),
            boot_volume: None,
        };

        if let Some(user_data) = request.cloud_init_user_data.as_deref() {
            self.apply_user_data_before_boot(&server, &handle, user_data)
                .await?;
        }

        // The user-data step above is the only path that performs the full
        // destroy-and-poll rollback. Attachment and power-on failures keep the
        // existing cleanup path because the cache volume may then be attached;
        // broader recovery for those paths is tracked in issue #154.
        //
        // A server that exists but cannot be finished is still a resource that
        // will bill. Report the failure as an uncertain allocation so the
        // benchmark records an identifier to look for, then attempt cleanup
        // before returning the original reason.
        let created = CreatedInstance {
            request,
            server: &server,
            plan: &resolved.plan,
            handle,
        };
        match self.finish_created_server(created, ledger).await {
            Ok(finished) => Ok(finished),
            Err(failure) => {
                self.notify_lifecycle(
                    &crate::bench::lifecycle::LifecycleEvent::AllocationUncertain {
                        provider: String::from(PROVIDER_NAME),
                        location: failure.handle.zone.clone(),
                        reason: format!(
                            "instance {} was created but could not be finished: {}",
                            failure.handle.id, failure.error
                        ),
                        resource_id: Some(failure.handle.id.clone()),
                    },
                );
                Err(self.clean_up_after_failed_create(failure).await)
            }
        }
    }

    /// Checks that the created server is stopped, then uploads its user-data.
    ///
    /// The state check is strict because an upload after boot would not affect
    /// the running instance's cloud-init. A server that is already running is
    /// therefore rolled back rather than allowed to continue without the
    /// payload the caller asked for.
    ///
    /// # Examples
    ///
    /// ```ignore
    /// // A stopped server accepts the upload.
    /// backend
    ///     .apply_user_data_before_boot(&stopped, &handle, "#cloud-config\n")
    ///     .await?;
    ///
    /// // A running server is refused before any upload.
    /// let err = backend
    ///     .apply_user_data_before_boot(&running, &handle, "#cloud-config\n")
    ///     .await
    ///     .unwrap_err();
    /// assert!(matches!(err, ScalewayBackendError::UserDataFailed { .. }));
    /// ```
    async fn apply_user_data_before_boot(
        &self,
        server: &CreatedServer,
        handle: &InstanceHandle,
        user_data: &str,
    ) -> Result<(), ScalewayBackendError> {
        if server.state != "stopped" {
            let failure = ScalewayBackendError::UserDataFailed {
                instance_id: server.id.clone(),
                message: format!(
                    "cloud-init user-data requires a stopped instance, but the provider \
                     reported state '{}'",
                    server.state
                ),
            };
            return Err(self
                .roll_back_user_data_failure(handle, server, failure)
                .await);
        }

        if let Err(failure) = self.set_cloud_init_user_data(handle, user_data).await {
            return Err(self
                .roll_back_user_data_failure(handle, server, failure)
                .await);
        }

        Ok(())
    }

    /// Destroys a server whose user-data step failed, preserving both errors.
    ///
    /// No cache volume is attached at this point, so the server can be stopped
    /// and deleted without risking persistent storage. The create response is
    /// passed through because its state and permitted actions decide whether a
    /// shutdown is needed before the delete. A failed rollback reports both
    /// failures rather than hiding the original one.
    ///
    /// # Examples
    ///
    /// ```ignore
    /// // A successful rollback returns the original user-data failure.
    /// let err = backend
    ///     .roll_back_user_data_failure(&handle, &stopped, user_error)
    ///     .await;
    /// assert!(matches!(err, ScalewayBackendError::UserDataFailed { .. }));
    ///
    /// // A failed rollback preserves both errors.
    /// let err = backend
    ///     .roll_back_user_data_failure(&handle, &running, user_error)
    ///     .await;
    /// assert!(matches!(err, ScalewayBackendError::UserDataRollbackFailed { .. }));
    /// ```
    async fn roll_back_user_data_failure(
        &self,
        handle: &InstanceHandle,
        created: &CreatedServer,
        failure: ScalewayBackendError,
    ) -> ScalewayBackendError {
        match self.stop_and_delete_for_rollback(handle, created).await {
            Ok(()) => failure,
            Err(cleanup) => ScalewayBackendError::UserDataRollbackFailed {
                primary: Box::new(failure),
                cleanup: Box::new(cleanup),
            },
        }
    }

    /// Stops a server that is still running, then deletes it and confirms it
    /// is gone.
    ///
    /// The raw delete used by teardown is rejected while a server is running
    /// (the probe in issue #154 saw `precondition_failed`), so the rollback
    /// uses the create response's permitted actions to power the server off
    /// and waits for the `stopped` state before deleting. A state that offers
    /// no stop action is reported rather than deleting blindly.
    ///
    /// # Examples
    ///
    /// ```ignore
    /// // A stopped server is deleted directly.
    /// backend.stop_and_delete_for_rollback(&handle, &stopped).await?;
    ///
    /// // A running server is powered off and confirmed stopped first.
    /// backend.stop_and_delete_for_rollback(&handle, &running).await?;
    ///
    /// // No advertised stop action leaves the server in place.
    /// let err = backend
    ///     .stop_and_delete_for_rollback(&handle, &unstoppable)
    ///     .await
    ///     .unwrap_err();
    /// assert!(matches!(err, ScalewayBackendError::PowerOffNotAllowed { .. }));
    /// ```
    async fn stop_and_delete_for_rollback(
        &self,
        handle: &InstanceHandle,
        created: &CreatedServer,
    ) -> Result<(), ScalewayBackendError> {
        use crate::bench::lifecycle::LifecycleEvent;

        if created.state != "stopped" {
            let action = Self::stop_action(&created.allowed_actions).ok_or_else(|| {
                ScalewayBackendError::PowerOffNotAllowed {
                    instance_id: handle.id.clone(),
                    state: created.state.clone(),
                }
            })?;
            self.send_instance_action(handle, action).await?;
            if self.wait_until_stopped(handle).await? == ShutdownOutcome::Gone {
                // No delete was issued, so there is no teardown to report.
                return Ok(());
            }
        }

        self.notify_lifecycle(&LifecycleEvent::TeardownRequested {
            provider: String::from(PROVIDER_NAME),
            resource_id: handle.id.clone(),
        });
        if let Err(error) = self.delete_instance(handle).await {
            self.notify_lifecycle(&LifecycleEvent::TeardownUnverified {
                provider: String::from(PROVIDER_NAME),
                resource_id: handle.id.clone(),
                reason: error.to_string(),
            });
            return Err(error);
        }
        match self.wait_until_gone(handle).await {
            Ok(()) => {
                self.notify_lifecycle(&LifecycleEvent::TeardownVerified {
                    provider: String::from(PROVIDER_NAME),
                    resource_id: handle.id.clone(),
                });
                Ok(())
            }
            Err(error) => {
                self.notify_lifecycle(&LifecycleEvent::TeardownUnverified {
                    provider: String::from(PROVIDER_NAME),
                    resource_id: handle.id.clone(),
                    reason: error.to_string(),
                });
                Err(error)
            }
        }
    }

    /// Picks the provider action that stops a server, preferring immediate
    /// power-off over the graceful stop.
    ///
    /// # Examples
    ///
    /// ```ignore
    /// // The immediate power-off is preferred when both are advertised.
    /// let actions = vec![String::from("stop"), String::from("poweroff")];
    /// assert_eq!(ScalewayBackend::stop_action(&actions), Some("poweroff"));
    ///
    /// // A server with no advertised stop action yields none.
    /// assert_eq!(ScalewayBackend::stop_action(&[]), None);
    /// ```
    fn stop_action(allowed_actions: &[String]) -> Option<&'static str> {
        ["poweroff", "stop"].into_iter().find(|candidate| {
            allowed_actions
                .iter()
                .any(|allowed| allowed.as_str() == *candidate)
        })
    }
}

impl Backend for ScalewayBackend {
    type Error = ScalewayBackendError;

    fn preflight<'a>(
        &'a self,
        request: &'a InstanceRequest,
    ) -> BackendFuture<'a, BootVolumePlan, Self::Error> {
        Box::pin(async move { self.resolve_boot_plan(request).await })
    }

    fn create<'a>(
        &'a self,
        request: &'a InstanceRequest,
        ledger: &'a ResourceLedger,
    ) -> BackendFuture<'a, InstanceHandle, Self::Error> {
        Box::pin(async move {
            // Resolve once per create: the plan and the image ID come from the
            // same reading of the catalogue. A separate preflight reads again,
            // so a provider change between the two calls can still alter the
            // plan or fail the create.
            let resolved = self.resolve_plan_and_image(request).await?;

            // Nothing has been created yet, so the journal's in-flight marker
            // is written only once the request is about to be sent.
            ledger
                .persist_initial()
                .map_err(|error| journal_error(&error))?;
            ledger
                .mark_pending_create(PendingCreate::Server)
                .map_err(|error| journal_error(&error))?;
            ledger.record(
                ResourceRef::image(&resolved.image_id, &request.zone),
                Disposition::Borrowed,
            );

            match self
                .create_with_resolved_image(request, &resolved, ledger)
                .await
            {
                Ok(handle) => Ok(handle),
                Err(error @ ScalewayBackendError::AllocationOutcomeUnknown { .. }) => {
                    ledger.mark_outcome_unknown();
                    Err(error)
                }
                Err(error) => {
                    settle_create(ledger);
                    Err(error)
                }
            }
        })
    }

    fn wait_for_ready<'a>(
        &'a self,
        handle: &'a InstanceHandle,
    ) -> BackendFuture<'a, InstanceNetworking, Self::Error> {
        Box::pin(async move {
            let networking = self.wait_for_public_ip(handle).await?;
            self.wait_for_ssh_ready(handle, &networking).await?;
            Ok(networking)
        })
    }

    fn destroy(&self, handle: InstanceHandle) -> BackendFuture<'_, (), Self::Error> {
        Box::pin(async move {
            use crate::bench::lifecycle::LifecycleEvent;

            self.notify_lifecycle(&LifecycleEvent::TeardownRequested {
                provider: String::from(PROVIDER_NAME),
                resource_id: handle.id.clone(),
            });
            if let Err(err) = self.delete_instance(&handle).await {
                self.notify_lifecycle(&LifecycleEvent::TeardownUnverified {
                    provider: String::from(PROVIDER_NAME),
                    resource_id: handle.id.clone(),
                    reason: err.to_string(),
                });
                return Err(err);
            }
            match self.wait_until_gone(&handle).await {
                Ok(()) => {
                    self.notify_lifecycle(&LifecycleEvent::TeardownVerified {
                        provider: String::from(PROVIDER_NAME),
                        resource_id: handle.id.clone(),
                    });
                    Ok(())
                }
                Err(err) => {
                    self.notify_lifecycle(&LifecycleEvent::TeardownUnverified {
                        provider: String::from(PROVIDER_NAME),
                        resource_id: handle.id.clone(),
                        reason: err.to_string(),
                    });
                    Err(err)
                }
            }
        })
    }

    fn cleanup<'a>(
        &'a self,
        ledger: &'a ResourceLedger,
    ) -> BackendFuture<'a, CleanupReport, CleanupFailure> {
        Box::pin(async move { self.cleanup_ledger(ledger).await })
    }
}

impl VolumeBackend for ScalewayBackend {
    fn create_volume<'a>(
        &'a self,
        request: &'a VolumeRequest,
        ledger: &'a ResourceLedger,
    ) -> BackendFuture<'a, VolumeHandle, Self::Error> {
        Box::pin(async move { Self::create_volume(self, request, ledger).await })
    }
}

/// Maps a journal persistence failure onto the backend error.
fn journal_error(error: &crate::ownership::LedgerPersistError) -> ScalewayBackendError {
    ScalewayBackendError::Journal {
        message: error.to_string(),
    }
}

/// Clears the in-flight create marker, keeping the journal unresolved on
/// failure.
fn settle_create(ledger: &ResourceLedger) {
    if ledger.clear_pending_create().is_err() {
        ledger.mark_outcome_unknown();
    }
}

/// Provider name every Scaleway lifecycle event carries.
pub(super) const PROVIDER_NAME: &str = "scaleway";

/// Returns whether a create failure might still have created a resource.
///
/// Only an uncertain `Provider` failure qualifies: a transport, response-read,
/// or response-parse failure may have reached the provider. A validation
/// failure, a definite rejection, an unavailable instance type, or an image
/// lookup failure cannot have created anything.
pub(super) const fn may_have_created(err: &ScalewayBackendError) -> bool {
    matches!(err, ScalewayBackendError::Provider { .. })
}

#[cfg(test)]
#[path = "backend_impl_tests.rs"]
mod tests;
