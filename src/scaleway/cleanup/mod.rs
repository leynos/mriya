//! Ownership-aware cleanup for the Scaleway backend.
//!
//! Cleanup is driven entirely by the ledger. For each owned server it powers
//! the guest off, detaches every volume the ledger does not own as a transient
//! resource, deletes the server, and verifies it is gone. Owned volumes and
//! public IPs are then deleted through the API that owns each one and verified
//! absent; a public IP that is also listed as unaccounted for is retained as
//! residual instead, because its ownership was never proven. An owned public
//! IP is released only when the provider reports it dynamic and the journal
//! did not record it static: an older journal could record a contradictory
//! address as owned with no guard, and journal version 1 cannot distinguish
//! that writer from the current one. While an unaccounted entry names no
//! identifier or its count is unknown, every owned public IP is retained,
//! because any of them could be that allocation. Retained and borrowed volumes
//! are re-checked at the end: they must still exist and must no longer be
//! attached.
//!
//! Every step's result is collected, so one failure does not hide another; a
//! confirmed absence is success, and an authentication or authorization
//! failure is a failure, never a silent pass.

mod addresses;
mod reconcile;
mod root_evidence;
mod root_tag;
mod server;
mod teardown;

use addresses::{address_retention, clean_owned_ips};
use reconcile::{reconcile_missing_server, reconcile_missing_volume};
use root_evidence::{ReportedRoot, settle_reported_root};
use root_tag::tag_owned_roots;
use server::clean_owned_server;

use crate::{
    cleanup::{CleanupFailure, CleanupReport},
    ownership::{Disposition, ResourceKind, ResourceLedger, ResourceRef, StorageFamily},
    scaleway::{
        RunIdentity,
        ScalewayBackend,
        ScalewayBackendError,
        cleanup_support::{CleanupAccumulator, VolumeState, owned_ids},
        cleanup_volumes::{self, AmbientProtection, VolumeProtection},
        lifecycle::models::Presence,
        ports::{ProviderReads, ProviderWrites},
    },
};

/// How one pass of a present server's teardown ended.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum TeardownAttempt {
    /// The pass ran to completion or reported its own failure.
    Finished,
    /// A teardown read or detach answered not found; a 404 is evidence, not
    /// proof, so absence must be confirmed before acting on it.
    Vanished,
}

/// The provider capabilities ownership-aware cleanup needs.
pub(super) trait CleanupProvider: ProviderReads + ProviderWrites {
    /// Returns the production identity whose tags owned resources must carry.
    ///
    /// Cleanup tags an owned root before its server is deleted so a later
    /// failure cannot strand an untagged volume. A backend without an
    /// installed identity returns `None`, leaving tagging to the caller.
    fn production_identity(&self) -> Option<&RunIdentity> { None }

    /// Records a recovered resource for forced-exit diagnostics.
    ///
    /// # Parameters
    ///
    /// - `kind`: short resource kind such as `instance` or `volume`.
    /// - `id`: provider identifier of the recovered resource.
    fn record_known_resource(&self, kind: &str, id: &str) { let _ = (kind, id); }
}

impl CleanupProvider for ScalewayBackend {
    fn production_identity(&self) -> Option<&RunIdentity> { self.run_identity.as_ref() }

    fn record_known_resource(&self, kind: &str, id: &str) { self.record_resource(kind, id); }
}

/// Removes every owned resource and verifies the resulting state.
///
/// See [`crate::backend::Backend::cleanup`] for the contract.
///
/// # Errors
///
/// Returns [`CleanupFailure`] naming the residual resources and the causes
/// that prevented verification.
/// Removes every owned resource and verifies the resulting state.
///
/// Production enters through this helper with the backend supplying the
/// provider ports; [`cleanup_ledger_with`] accepts an injected volume
/// protection port for tests.
///
/// # Errors
///
/// Returns [`CleanupFailure`] naming the residual resources and the causes
/// that prevented verification.
pub(in crate::scaleway) async fn cleanup_ledger<P: CleanupProvider>(
    provider: &P,
    ledger: &ResourceLedger,
) -> Result<CleanupReport, CleanupFailure> {
    cleanup_ledger_with(provider, ledger, &AmbientProtection).await
}

/// Removes every owned resource, stopping new work once `deadline` passes.
///
/// The budget is cooperative: a provider request already in flight is awaited
/// to its bounded response, and resources not reached are reported residual
/// rather than abandoned.
///
/// # Errors
///
/// Returns [`CleanupFailure`] naming the residual resources and the causes
/// that prevented verification.
pub(in crate::scaleway) async fn cleanup_ledger_until<P: CleanupProvider>(
    provider: &P,
    ledger: &ResourceLedger,
    deadline: Option<std::time::Instant>,
) -> Result<CleanupReport, CleanupFailure> {
    cleanup_ledger_inner(provider, ledger, &AmbientProtection, deadline).await
}

/// Removes every owned resource using an injected volume protection.
///
/// # Errors
///
/// Returns [`CleanupFailure`] naming the residual resources and the causes
/// that prevented verification.
pub(in crate::scaleway) async fn cleanup_ledger_with<P: CleanupProvider>(
    provider: &P,
    ledger: &ResourceLedger,
    protection: &impl VolumeProtection,
) -> Result<CleanupReport, CleanupFailure> {
    cleanup_ledger_inner(provider, ledger, protection, None).await
}

/// Shared cleanup implementation with an optional cooperative deadline.
async fn cleanup_ledger_inner<P: CleanupProvider>(
    provider: &P,
    ledger: &ResourceLedger,
    protection: &impl VolumeProtection,
    deadline: Option<std::time::Instant>,
) -> Result<CleanupReport, CleanupFailure> {
    let mut acc = CleanupAccumulator::new(ledger.scope().project_id);
    acc.set_deadline(deadline);

    reconcile_missing_server(provider, ledger, &mut acc).await;
    reconcile_missing_volume(provider, ledger, &mut acc).await;

    let root_resolved = resolve_reported_root(provider, ledger, &mut acc).await;
    let root_tagged = tag_owned_roots(provider, ledger, &mut acc).await;
    clean_owned_servers_with_guards(
        provider,
        ledger,
        &mut acc,
        ServerCleanupGuards {
            root_resolved,
            root_tagged,
            ..ServerCleanupGuards::default()
        },
    )
    .await;

    cleanup_volumes::clean_owned_volumes(provider, ledger, &mut acc, protection).await;
    clean_owned_ips(provider, ledger, &mut acc, &address_retention(ledger)).await;
    verify_preserved(provider, ledger, &mut acc).await;

    acc.finish(ledger.warnings())
}

/// Applies the reported-root outcome to the ledger and accumulator.
///
/// An owned root is written durably before any server is deleted; a failed
/// write or an unresolved lookup marks the allocation unknown, records the
/// cause, and keeps owned servers undeleted.
async fn resolve_reported_root<P: CleanupProvider>(
    provider: &P,
    ledger: &ResourceLedger,
    acc: &mut CleanupAccumulator,
) -> bool {
    if acc.deadline_expired() {
        acc.add_cause("teardown budget expired before the reported root was settled");
        return false;
    }
    apply_reported_root(ledger, acc, settle_reported_root(provider, ledger).await)
}

/// Applies one reported-root outcome to the ledger and accumulator.
///
/// Returns whether owned servers may be deleted: only a settled, absent, or
/// durably recorded root allows it.
fn apply_reported_root(
    ledger: &ResourceLedger,
    acc: &mut CleanupAccumulator,
    outcome: ReportedRoot,
) -> bool {
    match outcome {
        ReportedRoot::Settled | ReportedRoot::Absent => true,
        ReportedRoot::Owned { volume_id, family } => {
            record_owned_root(ledger, acc, &volume_id, family)
        }
        ReportedRoot::Unresolved { cause } => {
            ledger.mark_outcome_unknown_tolerant();
            acc.add_cause(cause);
            false
        }
    }
}

/// Records a resolved reported root as owned, blocking servers on failure.
fn record_owned_root(
    ledger: &ResourceLedger,
    acc: &mut CleanupAccumulator,
    volume_id: &str,
    family: StorageFamily,
) -> bool {
    let scope = ledger.scope();
    let kind = match family {
        StorageFamily::Block => ResourceKind::BlockVolume,
        StorageFamily::Instance => ResourceKind::InstanceVolume,
    };
    let resource =
        ResourceRef::new(kind, volume_id, scope.zone.as_str()).with_storage_family(family);
    if let Err(error) = ledger.record_durable(resource, Disposition::Owned) {
        ledger.mark_outcome_unknown_tolerant();
        acc.add_cause(format!(
            "reported root volume {volume_id} could not be recorded: {error}"
        ));
        return false;
    }
    true
}

/// Computes the address guard, marks an unknown outcome, and tears down
/// owned servers with the supplied root guards.
async fn clean_owned_servers_with_guards<P: CleanupProvider>(
    provider: &P,
    ledger: &ResourceLedger,
    acc: &mut CleanupAccumulator,
    root_guards: ServerCleanupGuards,
) {
    let public_addresses_unaccounted = ledger.has_unaccounted_public_addresses();
    if public_addresses_unaccounted {
        ledger.mark_outcome_unknown_tolerant();
    }
    clean_owned_servers(
        provider,
        ledger,
        acc,
        ServerCleanupGuards {
            public_addresses_unaccounted,
            ..root_guards
        },
    )
    .await;
}

/// Tears down owned servers, blocking them first while a guard is unresolved.
///
/// A resolved root and accounted addresses let each server be torn down
/// independently. When the reported root could not be resolved, every owned
/// server is blocked so no server deletion can settle an unverified root.
/// While a reported public address is unaccounted for, every owned server is
/// blocked because deleting it could lose the only route to that address.
async fn clean_owned_servers<P: CleanupProvider>(
    provider: &P,
    ledger: &ResourceLedger,
    acc: &mut CleanupAccumulator,
    guards: ServerCleanupGuards,
) {
    for server in owned_ids(ledger, ResourceKind::Server) {
        if !guards.root_resolved {
            acc.block(
                server.clone(),
                "the server is retained while the create-time root volume is unproven",
            );
        }
        if !guards.root_tagged {
            acc.block(
                server.clone(),
                "the server is retained while the owned root volume could not be tagged",
            );
        }
        if guards.public_addresses_unaccounted {
            acc.block(
                server.clone(),
                "the server is retained while a reported public address is unaccounted for",
            );
        }
        if acc.deadline_expired() {
            acc.budget_expired(server);
            continue;
        }
        clean_owned_server(provider, &server, ledger, acc).await;
    }
}

/// The guards that decide whether an owned server may be torn down.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
struct ServerCleanupGuards {
    /// Whether the create-time root volume resolved or was confirmed absent.
    root_resolved: bool,
    /// Whether every owned root carries the installed production identity.
    root_tagged: bool,
    /// Whether a reported public address remains unaccounted for.
    public_addresses_unaccounted: bool,
}

/// Confirms every retained and borrowed volume survived, detached.
async fn verify_preserved<P: CleanupProvider>(
    provider: &P,
    ledger: &ResourceLedger,
    acc: &mut CleanupAccumulator,
) {
    let preserved = ledger
        .entries()
        .into_iter()
        .filter(|entry| !entry.disposition.is_deletable())
        .filter(|entry| {
            matches!(
                entry.resource.kind(),
                ResourceKind::InstanceVolume | ResourceKind::BlockVolume
            )
        })
        .map(|entry| entry.resource)
        .collect::<Vec<_>>();

    for resource in preserved {
        if acc.deadline_expired() {
            acc.budget_expired(resource);
            continue;
        }
        match volume_state(provider, &resource, &acc.project_id).await {
            Ok(VolumeState::Detached) => acc.preserved(resource),
            Ok(VolumeState::AttachedTo(server)) => acc.add(
                resource,
                format!("preserved volume is still attached to server {server}"),
            ),
            Ok(VolumeState::Absent) => {
                acc.add(resource, "preserved volume is missing");
            }
            Err(error) => acc.add(resource, error.to_string()),
        }
    }
}

/// Resolves the state of a recorded volume through its owning API.
pub(super) async fn volume_state<P: CleanupProvider>(
    provider: &P,
    resource: &ResourceRef,
    project_id: &str,
) -> Result<VolumeState, ScalewayBackendError> {
    if resource.kind() == ResourceKind::BlockVolume {
        return block_volume_state(provider, resource, project_id).await;
    }
    instance_volume_state(provider, resource, project_id).await
}

/// Resolves a Block Storage volume's state through the Block API.
async fn block_volume_state<P: CleanupProvider>(
    provider: &P,
    resource: &ResourceRef,
    project_id: &str,
) -> Result<VolumeState, ScalewayBackendError> {
    let state = match provider.block_volume_presence(resource, project_id).await? {
        Presence::ConfirmedAbsent => VolumeState::Absent,
        Presence::Present(volume) if volume.is_in_use() => {
            VolumeState::AttachedTo(String::from("an instance"))
        }
        Presence::Present(_) => VolumeState::Detached,
    };
    Ok(state)
}

/// Resolves an Instances API volume's state through the Instances API.
async fn instance_volume_state<P: CleanupProvider>(
    provider: &P,
    resource: &ResourceRef,
    project_id: &str,
) -> Result<VolumeState, ScalewayBackendError> {
    let state = match provider
        .instance_volume_presence(resource, project_id)
        .await?
    {
        Presence::ConfirmedAbsent => VolumeState::Absent,
        Presence::Present(volume) => {
            match volume.server.filter(|server| !server.id.trim().is_empty()) {
                Some(server) => VolumeState::AttachedTo(server.id),
                None => VolumeState::Detached,
            }
        }
    };
    Ok(state)
}
