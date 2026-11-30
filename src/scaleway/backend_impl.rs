//! The Scaleway adapter's implementation of the `Backend` and `VolumeBackend`
//! ports.
//!
//! Kept apart from the adapter's construction and request-building helpers so
//! the port implementation reads as one lifecycle: create, wait, destroy, plus
//! the two volume operations. Observation events are emitted around the calls
//! that have provider consequences.

use super::{ScalewayBackend, ScalewayBackendError};
use crate::{
    backend::{
        Backend,
        BackendFuture,
        InstanceHandle,
        InstanceNetworking,
        InstanceRequest,
        ProvisionedDetails,
    },
    boot_volume::BootVolumePlan,
    scaleway::lifecycle::CreatedInstance,
    volume::{VolumeBackend, VolumeHandle, VolumeRequest},
};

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
            let submitted_image_id = resolved.image_id.clone();
            let plan = resolved.plan;

            let server = self
                .create_instance_stopped_observed(request, &submitted_image_id, &plan)
                .await?;

            let handle = InstanceHandle {
                id: server.id.clone(),
                zone: request.zone.clone(),
                boot_volume: None,
                provisioned: Some(ProvisionedDetails {
                    submitted_image_id: Some(submitted_image_id),
                    provider_image_id: server.image.as_ref().map(|image| image.id.clone()),
                    provider_image_name: server.image.as_ref().and_then(|image| image.name.clone()),
                    reported_commercial_type: server.commercial_type.clone(),
                }),
            };

            // A server that exists but cannot be finished is still a resource
            // that will bill. Report the failure as an uncertain allocation so
            // the benchmark records an identifier to look for, then attempt
            // cleanup before returning the original reason.
            let created = CreatedInstance {
                request,
                server: &server,
                plan: &plan,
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
