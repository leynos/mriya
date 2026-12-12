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
        ledger: &'a ResourceLedger,
    ) -> BackendFuture<'a, InstanceHandle, Self::Error> {
        Box::pin(async move {
            // The POST and reconciliation must use the same scope: the request
            // names the zone and project, while recovery lists by the ledger's
            // scope. A mismatch would create a server the journal cannot find,
            // so it is refused before the catalogue or any provider request.
            ensure_request_scope(request, ledger)?;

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
                Err(error) => {
                    // Only a refusal the provider actually made proves nothing
                    // was allocated. Every other failure - a transport error, a
                    // journal failure, an unreadable or malformed success, or a
                    // failed reconciliation - keeps the in-flight marker and
                    // marks the outcome unknown so recovery reconciles the tag.
                    settle_failed_create(ledger, &error);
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

impl ScalewayBackend {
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
    pub(super) fn stop_action(allowed_actions: &[String]) -> Option<&'static str> {
        ["poweroff", "stop"].into_iter().find(|candidate| {
            allowed_actions
                .iter()
                .any(|allowed| allowed.as_str() == *candidate)
        })
    }
}

/// Maps a journal persistence failure onto the backend error.
fn journal_error(error: &crate::ownership::LedgerPersistError) -> ScalewayBackendError {
    ScalewayBackendError::Journal {
        message: error.to_string(),
    }
}

/// Refuses a create whose request scope differs from the ledger's.
///
/// The POST is addressed by the request's zone and project, while recovery
/// lists by the ledger's scope. A mismatch would create a server the durable
/// tag cannot find, so it is refused before any provider request.
///
/// # Errors
///
/// Returns [`ScalewayBackendError::Validation`] naming the first field that
/// differs.
fn ensure_request_scope(
    request: &InstanceRequest,
    ledger: &ResourceLedger,
) -> Result<(), ScalewayBackendError> {
    let scope = ledger.scope();
    if request.zone != scope.zone {
        return Err(ScalewayBackendError::Validation(format!(
            "request zone {request_zone} does not match the ownership ledger scope {ledger_zone}; \
             refusing to create a server reconciliation cannot find",
            request_zone = request.zone,
            ledger_zone = scope.zone,
        )));
    }
    if request.project_id != scope.project_id {
        return Err(ScalewayBackendError::Validation(format!(
            "request project {request_project} does not match the ownership ledger scope \
             {ledger_project}; refusing to create a server reconciliation cannot find",
            request_project = request.project_id,
            ledger_project = scope.project_id,
        )));
    }
    Ok(())
}

/// Reports whether `error` proves the provider created nothing.
///
/// A validation refusal never reached the provider, and a rejection or an
/// unavailable instance type is the provider's own 4xx decision. Every other
/// failure may have left an allocation behind, so it must not settle the
/// pending marker.
pub(super) const fn settles_create(error: &ScalewayBackendError) -> bool {
    matches!(
        error,
        ScalewayBackendError::Validation(_)
            | ScalewayBackendError::Rejected { .. }
            | ScalewayBackendError::InstanceTypeUnavailable { .. }
    )
}

/// Settles or keeps the in-flight marker after a failed create.
///
/// A definite refusal settles the marker; every other failure keeps it and
/// marks the outcome unknown, so recovery reconciles the allocation tag.
fn settle_failed_create(ledger: &ResourceLedger, error: &ScalewayBackendError) {
    if settles_create(error) {
        settle_create(ledger);
    } else {
        ledger.mark_outcome_unknown();
    }
}

/// Clears the in-flight create marker, keeping the journal unresolved on
/// failure.
pub(super) fn settle_create(ledger: &ResourceLedger) {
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
