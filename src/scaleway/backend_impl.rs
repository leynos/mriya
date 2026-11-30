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
    volume::{
        TeardownFailure,
        VolumeBackend,
        VolumeHandle,
        VolumeRequest,
        VolumeState,
        VolumeStatus,
    },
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
            self.create_with_plan_and_image(request, &resolved.image_id, &resolved.plan)
                .await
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

    fn cache_may_be_attached(error: &Self::Error) -> bool { error.cache_may_be_attached() }
}

impl VolumeBackend for ScalewayBackend {
    fn create_volume<'a>(
        &'a self,
        request: &'a VolumeRequest,
    ) -> BackendFuture<'a, VolumeHandle, Self::Error> {
        Box::pin(async move { Self::create_volume(self, request).await })
    }

    fn get_volume<'a>(
        &'a self,
        zone: &'a str,
        volume_id: &'a str,
    ) -> BackendFuture<'a, VolumeState, Self::Error> {
        Box::pin(async move { Self::get_volume(self, zone, volume_id).await })
    }

    fn wait_for_volume_status<'a>(
        &'a self,
        zone: &'a str,
        volume_id: &'a str,
        status: VolumeStatus,
    ) -> BackendFuture<'a, VolumeState, Self::Error> {
        Box::pin(async move { Self::wait_for_volume_status(self, zone, volume_id, status).await })
    }

    fn is_volume_absent(error: &Self::Error) -> bool {
        matches!(error, ScalewayBackendError::VolumeNotInZone { .. })
    }

    fn delete_volume<'a>(&'a self, handle: &'a VolumeHandle) -> BackendFuture<'a, (), Self::Error> {
        Box::pin(async move { Self::delete_volume(self, handle).await })
    }

    fn attach_volume<'a>(
        &'a self,
        handle: &'a InstanceHandle,
        volume_id: &'a str,
    ) -> BackendFuture<'a, (), Self::Error> {
        Box::pin(async move { Self::attach_volume_to_current_map(self, handle, volume_id).await })
    }

    fn detach_volume<'a>(
        &'a self,
        handle: &'a InstanceHandle,
        volume_id: &'a str,
    ) -> BackendFuture<'a, (), Self::Error> {
        Box::pin(async move { Self::detach_volume(self, handle, volume_id).await })
    }

    fn teardown<'a>(
        &'a self,
        handle: &'a InstanceHandle,
        volume_id: Option<&'a str>,
    ) -> BackendFuture<'a, (), TeardownFailure<Self::Error>> {
        Box::pin(async move { Self::teardown_instance(self, handle, volume_id).await })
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
