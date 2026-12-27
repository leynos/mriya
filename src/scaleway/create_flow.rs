//! The create half of the Scaleway adapter: server creation, user-data,
//! rollback, and the cheap teardown used when a create fails.
//!
//! Kept apart from the port implementation so each file stays reviewable on its
//! own: this module owns the order in which a server is created, uploaded,
//! attached, and powered on; `backend_impl` owns the trait surface.

use super::{
    ScalewayBackend,
    ScalewayBackendError,
    backend_impl::{PROVIDER_NAME, settle_create},
};
use crate::{
    backend::{InstanceHandle, InstanceRequest},
    ownership::{AllocationScope, ResourceKind, ResourceLedger, StorageFamily},
    scaleway::lifecycle::{
        CreateFailure,
        CreatedInstance,
        CreatedServer,
        ResolvedBoot,
        ShutdownOutcome,
        records::{
            CreatedRoot,
            RecordCreateError,
            created_root,
            persist_created_server,
            record_created_root,
        },
    },
};

/// Maps a failure to record the created allocation onto a backend error.
///
/// A journal failure keeps the pending marker, which `Backend::create` leaves
/// in place for an unresolved outcome. A root volume that cannot be placed
/// under an API or whose create-time identity cannot be proven is reported as
/// an unknown allocation, because the server exists but cleanup cannot yet
/// say which volume is its root.
fn record_failure(
    error: RecordCreateError,
    request: &InstanceRequest,
    ledger: &ResourceLedger,
) -> ScalewayBackendError {
    match error {
        RecordCreateError::Persist(failure) => ScalewayBackendError::Journal {
            message: failure.to_string(),
        },
        RecordCreateError::UnresolvedRootFamily { volume_id, reason } => {
            ScalewayBackendError::AllocationOutcomeUnknown {
                kind: ResourceKind::Server,
                tag: ledger.tag().as_str().to_owned(),
                zone: request.zone.clone(),
                detail: format!(
                    "root volume {volume_id} storage family could not be resolved: {reason}"
                ),
            }
        }
        RecordCreateError::UnprovenRoot { reason } => {
            ScalewayBackendError::AllocationOutcomeUnknown {
                kind: ResourceKind::Server,
                tag: ledger.tag().as_str().to_owned(),
                zone: request.zone.clone(),
                detail: format!("the create-time root volume could not be proven: {reason}"),
            }
        }
    }
}

impl ScalewayBackend {
    /// Creates and finishes an instance from an already resolved boot plan.
    ///
    /// This is the part of [`crate::backend::Backend::create`] that follows
    /// catalogue and image resolution, kept separate so a loopback test can
    /// drive the lifecycle order without the API image lookup.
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
    /// // A scoped ledger bounds the scope every recorded resource belongs to.
    /// let ledger = ResourceLedger::in_memory(AllocationScope::new("fr-par-1", "proj-1"));
    ///
    /// // A stopped server is uploaded, attached, powered on, and returned.
    /// let handle = backend
    ///     .create_with_resolved_image(&request, &resolved, &ledger)
    ///     .await?;
    /// assert_eq!(handle.id, "srv-1");
    ///
    /// // A running server cannot take user-data before boot, so it is rolled back.
    /// let err = backend
    ///     .create_with_resolved_image(&request, &resolved, &ledger)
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

        // The server is billing from this point, so record it, its public
        // address, and the create-reported root identifier before any step
        // that can fail or be cancelled.
        let (scope, root_identity) = self
            .record_create_and_resolve_root(&server, request, ledger)
            .await?;

        self.tag_created_resources(&scope.zone, &server, root_identity.as_ref())
            .await?;

        let handle = InstanceHandle {
            id: server.id.clone(),
            zone: request.zone.clone(),
            boot_volume: None,
        };
        if self.stopped_before_boot(&handle) {
            return Ok(handle);
        }

        if let Some(user_data) = request.cloud_init_user_data.as_deref() {
            self.apply_user_data_before_boot(&server, &handle, user_data)
                .await?;
        }
        if self.stopped_before_boot(&handle) {
            return Ok(handle);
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
            Err(failure) => Err(self.handle_failed_create(failure).await),
        }
    }

    /// Reports whether the run stopped before the server booted.
    ///
    /// A stop recorded before boot must not apply user-data or power on; the
    /// caller still returns the server so teardown removes it, with its
    /// identifier recorded for forced-exit diagnostics.
    fn stopped_before_boot(&self, handle: &InstanceHandle) -> bool {
        if self.work_stopped_reason().is_none() {
            return false;
        }
        self.record_resource("instance", &handle.id);
        true
    }

    /// Persists the created server and resolves and records its root volume.
    async fn record_create_and_resolve_root(
        &self,
        server: &CreatedServer,
        request: &InstanceRequest,
        ledger: &ResourceLedger,
    ) -> Result<(AllocationScope, Option<(String, StorageFamily)>), ScalewayBackendError> {
        let scope = ledger.scope();
        persist_created_server(server, &scope.zone, ledger)
            .map_err(|error| record_failure(error, request, ledger))?;
        // The guard was written in the same snapshot as the server. Stop
        // before any further await or rollback: deleting the server could lose
        // the only route to an address the response could not account for.
        if ledger.has_unaccounted_public_addresses() {
            return Err(ScalewayBackendError::AllocationOutcomeUnknown {
                kind: ResourceKind::Server,
                tag: ledger.tag().as_str().to_owned(),
                zone: request.zone.clone(),
                detail: format!(
                    "the create response listed a public address that could not be accounted for, so server {} was left unresolved",
                    server.id
                ),
            });
        }
        let root = created_root(self, &scope, server, self.run_identity.as_ref()).await;
        let root_identity = match &root {
            CreatedRoot::Resolved { volume_id, family } => Some((volume_id.clone(), *family)),
            _ => None,
        };
        record_created_root(root, &scope.zone, ledger)
            .map_err(|error| record_failure(error, request, ledger))?;
        settle_create(ledger);
        Ok((scope, root_identity))
    }

    /// Reports an uncertain allocation and cleans up after a failed create.
    async fn handle_failed_create(&self, failure: Box<CreateFailure>) -> ScalewayBackendError {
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
        self.clean_up_after_failed_create(failure).await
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
}
