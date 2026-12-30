//! Reconciliation of an ambiguous server create by allocation tag.
//!
//! A create whose response never arrived may still have been applied. The tag
//! written to the request before it was sent is the only durable correlation,
//! so reconciliation lists by tag, re-reads the matched server, and reports an
//! unknown outcome when either step cannot settle the allocation.

use super::{
    super::{
        ScalewayBackend,
        ScalewayBackendError,
        ports::{ProviderEvents, ProviderReads},
    },
    create::CreatedServer,
    create_models::CreateReply,
    models::ServerModel,
};
use crate::{
    ownership::{AllocationScope, AllocationTag, ResourceKind},
    run_control::StopReason,
    scaleway::RunIdentity,
};

impl ScalewayBackend {
    /// Recovers a create interrupted by a stop, reporting the stop when no
    /// server was found.
    pub(in crate::scaleway) async fn recover_after_stop(
        &self,
        identity: &RunIdentity,
        reason: StopReason,
        target: &RecoveryTarget<'_>,
    ) -> Result<CreateReply<CreatedServer>, ScalewayBackendError> {
        let Some(created) = self.recover_stopped_create(identity, target).await? else {
            return Err(ScalewayBackendError::Stopped(reason));
        };
        self.record_resource("instance", &created.id);
        Ok(CreateReply::Reconciled(created))
    }

    /// Finds and re-reads a server created by a stopped run by exact run tag.
    ///
    /// The re-read must name the server the listing matched and stay inside
    /// the ledger's scope; a mismatch keeps the allocation unresolved, exactly
    /// as the allocation-tag path does, so another server can never be
    /// returned as this create's result.
    async fn recover_stopped_create(
        &self,
        identity: &RunIdentity,
        target: &RecoveryTarget<'_>,
    ) -> Result<Option<CreatedServer>, ScalewayBackendError> {
        let scope = target.scope;
        let Some(server) = self.find_server_by_identity(identity, scope).await? else {
            return Ok(None);
        };
        let handle = crate::backend::InstanceHandle {
            id: server.id.clone(),
            zone: scope.zone.clone(),
            boot_volume: None,
        };
        let fetched = self.get_instance(&handle).await.map_err(|error| {
            unknown_allocation(
                self,
                target.tag,
                scope,
                format!(
                    "{detail}; the stopped-run server {id} could not be read: {error}",
                    detail = target.detail,
                    id = server.id
                ),
            )
        })?;
        fetched
            .ensure_reconciled_identity(&server.id, scope)
            .map_err(|mismatch| {
                unknown_allocation(
                    self,
                    target.tag,
                    scope,
                    format!(
                        "{detail}; the stopped-run re-read server did not match: {mismatch}",
                        detail = target.detail
                    ),
                )
            })?;
        Ok(Some(fetched))
    }
}

/// The tag, scope, and description a stopped-run recovery reports on mismatch.
pub(in crate::scaleway) struct RecoveryTarget<'a> {
    /// Allocation tag written to the create request before it was sent.
    pub(in crate::scaleway) tag: &'a AllocationTag,
    /// Scope the allocation was recorded in.
    pub(in crate::scaleway) scope: &'a AllocationScope,
    /// Operator-facing description of why the create was ambiguous.
    pub(in crate::scaleway) detail: &'a str,
}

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
    /// Production run identity, when the create was part of a tagged run.
    ///
    /// When present, reconciliation lists by the exact run tag so a stopped
    /// run can adopt the server it created without retrying the create.
    pub(in crate::scaleway) run_identity: Option<&'a crate::scaleway::RunIdentity>,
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
    let found = find_reconciled_server(reads, events, &target).await?;
    let ReconcileTarget {
        tag,
        scope,
        run_identity,
        detail,
    } = target;
    let Some(server) = found else {
        return Err(unknown_allocation(
            events,
            tag,
            scope,
            if run_identity.is_some_and(|_| reads.is_run_stopped()) {
                format!("{detail}; the run was stopped before the create could be reconciled")
            } else {
                detail
            },
        ));
    };
    let id = server.id.clone();
    let handle = crate::backend::InstanceHandle {
        id: server.id,
        zone: scope.zone.clone(),
        boot_volume: None,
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
    events.record_known_resource("instance", &fetched.id);
    Ok(fetched)
}

/// Looks up the server a lost create may have produced.
///
/// A stopped run trusts only the exact run-tag lookup and does not retry the
/// allocation-tag listing; any listing or pairing failure is reported as an
/// unknown allocation.
async fn find_reconciled_server<R: ProviderReads, E: ProviderEvents>(
    reads: &R,
    events: &E,
    target: &ReconcileTarget<'_>,
) -> Result<Option<ServerModel>, ScalewayBackendError> {
    let tag = target.tag;
    let scope = target.scope;
    let detail = &target.detail;
    match target.run_identity {
        Some(identity) => match reads.reconcile_server_by_identity(identity, scope).await {
            Ok(Some(server)) => Ok(Some(server)),
            Ok(None) if reads.is_run_stopped() => Ok(None),
            Ok(None) => reads.reconcile_server(tag, scope).await.map_err(|error| {
                unknown_allocation(
                    events,
                    tag,
                    scope,
                    format!("{detail}; reconciliation failed: {error}"),
                )
            }),
            Err(error) => Err(unknown_allocation(
                events,
                tag,
                scope,
                format!("{detail}; reconciliation failed: {error}"),
            )),
        },
        None => reads.reconcile_server(tag, scope).await.map_err(|error| {
            unknown_allocation(
                events,
                tag,
                scope,
                format!("{detail}; reconciliation failed: {error}"),
            )
        }),
    }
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
