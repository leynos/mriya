//! Reconciliation of an ambiguous server create by allocation tag.
//!
//! A create whose response never arrived may still have been applied. The tag
//! written to the request before it was sent is the only durable correlation,
//! so reconciliation lists by tag, re-reads the matched server, and reports an
//! unknown outcome when either step cannot settle the allocation.

use super::{
    super::{
        ScalewayBackendError,
        ports::{ProviderEvents, ProviderReads},
    },
    create::CreatedServer,
};
use crate::ownership::{AllocationScope, AllocationTag, ResourceKind};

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
/// The allocation a reconciled create is looking for.
pub(in crate::scaleway) struct ReconcileTarget<'a> {
    /// Tag written to the request before it was sent.
    pub(in crate::scaleway) tag: &'a AllocationTag,
    /// Scope the allocation was recorded in.
    pub(in crate::scaleway) scope: &'a AllocationScope,
    /// Operator-facing description of why the create was ambiguous.
    pub(in crate::scaleway) detail: String,
}

/// Finds the server a lost create may have produced, or reports that its
/// outcome is unknown.
pub(in crate::scaleway) async fn reconcile_created_server<R: ProviderReads, E: ProviderEvents>(
    reads: &R,
    events: &E,
    target: ReconcileTarget<'_>,
) -> Result<CreatedServer, ScalewayBackendError> {
    let ReconcileTarget { tag, scope, detail } = target;
    let Some(server) = reads.reconcile_server(tag, scope).await.map_err(|error| {
        unknown_allocation(
            events,
            tag,
            scope,
            format!("{detail}; reconciliation failed: {error}"),
        )
    })?
    else {
        return Err(unknown_allocation(events, tag, scope, detail));
    };
    let id = server.id.clone();
    let handle = crate::backend::InstanceHandle {
        id: server.id,
        zone: scope.zone.clone(),
        boot_volume: None,
        provisioned: None,
    };
    let fetched = reads.get_instance(&handle).await.map_err(|error| {
        unknown_allocation(
            events,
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
            unknown_allocation(
                events,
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
fn unknown_allocation<E: ProviderEvents>(
    events: &E,
    tag: &AllocationTag,
    scope: &AllocationScope,
    detail: String,
) -> ScalewayBackendError {
    events.allocation_uncertain(scope, &detail);
    ScalewayBackendError::AllocationOutcomeUnknown {
        kind: ResourceKind::Server,
        tag: tag.as_str().to_owned(),
        zone: scope.zone.clone(),
        detail,
    }
}
