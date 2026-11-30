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
    scaleway::lifecycle::{CreatedInstance, CreatedServer, ResolvedBoot},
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
    pub(in crate::scaleway) async fn create_with_resolved_image(
        &self,
        request: &InstanceRequest,
        resolved: &ResolvedBoot,
    ) -> Result<InstanceHandle, ScalewayBackendError> {
        let server = self
            .create_instance_stopped_observed(request, &resolved.image_id, &resolved.plan)
            .await?;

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
        match self.finish_created_server(created).await {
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
            return Err(self.roll_back_user_data_failure(handle, failure).await);
        }

        if let Err(failure) = self.set_cloud_init_user_data(handle, user_data).await {
            return Err(self.roll_back_user_data_failure(handle, failure).await);
        }

        Ok(())
    }

    /// Destroys a server whose user-data step failed, preserving both errors.
    ///
    /// No cache volume is attached at this point, so the full destroy path can
    /// delete the server and poll until it disappears without risking
    /// persistent storage. A failed rollback reports both failures rather than
    /// hiding the original one.
    async fn roll_back_user_data_failure(
        &self,
        handle: &InstanceHandle,
        failure: ScalewayBackendError,
    ) -> ScalewayBackendError {
        match self.destroy(handle.clone()).await {
            Ok(()) => failure,
            Err(cleanup) => ScalewayBackendError::UserDataRollbackFailed {
                primary: Box::new(failure),
                cleanup: Box::new(cleanup),
            },
        }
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
    ) -> BackendFuture<'a, InstanceHandle, Self::Error> {
        Box::pin(async move {
            // Resolve once per create: the plan and the image ID come from the
            // same reading of the catalogue. A separate preflight reads again,
            // so a provider change between the two calls can still alter the
            // plan or fail the create.
            let resolved = self.resolve_plan_and_image(request).await?;
            self.create_with_resolved_image(request, &resolved).await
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
}

impl VolumeBackend for ScalewayBackend {
    fn create_volume<'a>(
        &'a self,
        request: &'a VolumeRequest,
    ) -> BackendFuture<'a, VolumeHandle, Self::Error> {
        Box::pin(async move { Self::create_volume(self, request).await })
    }

    fn detach_volume<'a>(
        &'a self,
        handle: &'a InstanceHandle,
        volume_id: &'a str,
    ) -> BackendFuture<'a, (), Self::Error> {
        Box::pin(async move { Self::detach_volume(self, handle, volume_id).await })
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
mod tests {
    //! Tests for allocation-uncertainty classification.

    use super::{ScalewayBackendError, may_have_created};

    #[test]
    fn only_an_uncertain_provider_failure_may_have_created_a_resource() {
        assert!(may_have_created(&ScalewayBackendError::Provider {
            message: String::from("connection reset"),
        }));
    }

    #[test]
    fn a_validation_rejection_cannot_have_created_a_resource() {
        assert!(!may_have_created(&ScalewayBackendError::Validation(
            String::from("zone")
        )));
        assert!(!may_have_created(&ScalewayBackendError::Rejected {
            message: String::from("no such image"),
        }));
        assert!(!may_have_created(
            &ScalewayBackendError::InstanceTypeUnavailable {
                instance_type: String::from("DEV1-XL"),
                zone: String::from("fr-par-1"),
            }
        ));
    }

    #[test]
    fn a_definite_rejection_says_the_provider_refused() {
        let error = ScalewayBackendError::Rejected {
            message: String::from("no such image"),
        };
        assert!(error.to_string().contains("rejected"), "{error}");
    }
}
