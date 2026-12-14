//! Reconciliation of an ambiguous server create by allocation tag.
//!
//! A create whose response never arrived may still have been applied. The tag
//! written to the request before it was sent is the only durable correlation,
//! so reconciliation lists by tag, re-reads the matched server, and reports an
//! unknown outcome when either step cannot settle the allocation.

use super::{
    super::{ScalewayBackend, ScalewayBackendError},
    create::CreatedServer,
};
use crate::ownership::{AllocationScope, AllocationTag, ResourceKind};

impl ScalewayBackend {
    /// Finds the server a lost create may have produced, or reports that its
    /// outcome is unknown.
    ///
    /// Reconciliation lists by the allocation tag, then re-reads the server
    /// through the ordinary instance endpoint so the caller receives the same
    /// shape a create response would have produced. A failed listing or
    /// re-read does not prove the allocation absent, so both are reported as
    /// an unknown outcome rather than an ordinary provider error; the pending
    /// marker and the benchmark event then keep recovery looking for the tag.
    ///
    /// The re-read must name the server the listing matched and stay inside the
    /// recorded scope. A zone- or project-scoped GET that returns a different
    /// server would otherwise have that server recorded as owned.
    pub(in crate::scaleway) async fn reconcile_created_server(
        &self,
        tag: &AllocationTag,
        scope: &AllocationScope,
        detail: &str,
    ) -> Result<CreatedServer, ScalewayBackendError> {
        let Some(server) = self.reconcile_server(tag, scope).await.map_err(|error| {
            self.unknown_allocation(
                tag,
                scope,
                format!("{detail}; reconciliation failed: {error}"),
            )
        })?
        else {
            return Err(self.unknown_allocation(tag, scope, detail.to_owned()));
        };
        let id = server.id.clone();
        let handle = crate::backend::InstanceHandle {
            id: server.id,
            zone: scope.zone.clone(),
            boot_volume: None,
        };
        let fetched = self.get_instance(&handle).await.map_err(|error| {
            self.unknown_allocation(
                tag,
                scope,
                format!("{detail}; the reconciled server {id} could not be read: {error}"),
            )
        })?;
        // The follow-up read must name the server the listing matched and stay
        // inside the ledger's scope; otherwise the allocation is still
        // unresolved and its tag must remain recoverable.
        fetched
            .ensure_reconciled_identity(&id, scope)
            .map_err(|mismatch| {
                self.unknown_allocation(
                    tag,
                    scope,
                    format!("{detail}; the re-read server did not match: {mismatch}"),
                )
            })?;
        Ok(fetched)
    }

    /// Builds an unknown-outcome error and reports it to the lifecycle sink.
    ///
    /// The event carries no identifier because reconciliation is precisely
    /// the case where no trustworthy identifier is known; the tag in the error
    /// is the durable correlation recovery uses.
    fn unknown_allocation(
        &self,
        tag: &AllocationTag,
        scope: &AllocationScope,
        detail: String,
    ) -> ScalewayBackendError {
        self.notify_lifecycle(
            &crate::bench::lifecycle::LifecycleEvent::AllocationUncertain {
                provider: String::from(crate::scaleway::backend_impl::PROVIDER_NAME),
                location: scope.zone.clone(),
                reason: detail.clone(),
                resource_id: None,
            },
        );
        ScalewayBackendError::AllocationOutcomeUnknown {
            kind: ResourceKind::Server,
            tag: tag.as_str().to_owned(),
            zone: scope.zone.clone(),
            detail,
        }
    }
}
