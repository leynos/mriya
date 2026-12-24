//! Ownership-aware cleanup for the Scaleway backend.
//!
//! Cleanup is driven entirely by the ledger. For each owned server it powers
//! the guest off, detaches every volume the ledger does not own as a transient
//! resource, deletes the server, and verifies it is gone. Owned volumes and
//! public IPs are then deleted through the API that owns each one and verified
//! absent; a public IP that is also listed as unaccounted for is retained as
//! residual instead, because its ownership was never proven. Retained and
//! borrowed volumes are re-checked at the end: they must still exist and must
//! no longer be attached.
//!
//! Every step's result is collected, so one failure does not hide another; a
//! confirmed absence is success, and an authentication or authorization
//! failure is a failure, never a silent pass.

mod reconcile;
mod root_evidence;
mod server;

use reconcile::{reconcile_missing_server, reconcile_missing_volume};
use root_evidence::{ReportedRoot, settle_reported_root};
use server::clean_owned_server;

use crate::{
    cleanup::{CleanupFailure, CleanupReport},
    ownership::{Disposition, ResourceKind, ResourceLedger, ResourceRef, StorageFamily},
    scaleway::{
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
pub(super) trait CleanupProvider: ProviderReads + ProviderWrites {}

impl<T: ProviderReads + ProviderWrites> CleanupProvider for T {}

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
    let mut acc = CleanupAccumulator::new(ledger.scope().project_id);

    reconcile_missing_server(provider, ledger, &mut acc).await;
    reconcile_missing_volume(provider, ledger, &mut acc).await;

    let root_resolved = resolve_reported_root(provider, ledger, &mut acc).await;
    let public_addresses_unaccounted = ledger.has_unaccounted_public_addresses();
    if public_addresses_unaccounted {
        ledger.mark_outcome_unknown_tolerant();
    }
    clean_owned_servers(
        provider,
        ledger,
        &mut acc,
        ServerCleanupGuards {
            root_resolved,
            public_addresses_unaccounted,
        },
    )
    .await;

    cleanup_volumes::clean_owned_volumes(provider, ledger, &mut acc, protection).await;
    clean_owned_ips(provider, ledger, &mut acc, &protected_address_ids(ledger)).await;
    verify_preserved(provider, ledger, &mut acc).await;

    acc.report.warnings.extend(ledger.warnings());
    let CleanupAccumulator {
        report, failure, ..
    } = acc;
    if failure.is_empty() {
        return Ok(report);
    }
    Err(failure)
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
        if guards.public_addresses_unaccounted {
            acc.block(
                server.clone(),
                "the server is retained while a reported public address is unaccounted for",
            );
        }
        clean_owned_server(provider, &server, ledger, acc).await;
    }
}

/// The guards that decide whether an owned server may be torn down.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct ServerCleanupGuards {
    /// Whether the create-time root volume resolved or was confirmed absent.
    root_resolved: bool,
    /// Whether a reported public address remains unaccounted for.
    public_addresses_unaccounted: bool,
}

/// Returns the public-address identifiers recorded as unaccounted for.
///
/// A journal written before duplicate metadata was reconciled can carry an
/// address as owned and also list it as unaccounted. Its ownership is then
/// not proven, so cleanup must not release it on the strength of the owned
/// entry alone.
fn protected_address_ids(ledger: &ResourceLedger) -> Vec<String> {
    ledger
        .unaccounted_public_addresses()
        .into_iter()
        .filter_map(|address| address.id().map(str::to_owned))
        .collect()
}

/// Releases every owned public IP and verifies its absence.
///
/// An address whose identifier is recorded as unaccounted for is retained as
/// residual instead of released: its ownership was never proven, even when an
/// earlier journal also recorded it as owned.
async fn clean_owned_ips<P: CleanupProvider>(
    provider: &P,
    ledger: &ResourceLedger,
    acc: &mut CleanupAccumulator,
    protected: &[String],
) {
    for resource in owned_ids(ledger, ResourceKind::PublicIp) {
        if protected.iter().any(|id| id == resource.id()) {
            acc.block(
                resource,
                "the public address is retained while it is listed as unaccounted for",
            );
            continue;
        }
        clean_owned_ip(provider, &resource, acc).await;
    }
}

/// Releases one owned public IP and verifies its absence.
async fn clean_owned_ip<P: CleanupProvider>(
    provider: &P,
    resource: &ResourceRef,
    acc: &mut CleanupAccumulator,
) {
    match provider.ip_presence(resource, &acc.project_id).await {
        Ok(Presence::ConfirmedAbsent) => acc.removed(resource.clone()),
        Ok(Presence::Present(_)) => {
            release_present_ip(provider, resource, acc).await;
        }
        Err(error) => acc.add(resource.clone(), error.to_string()),
    }
}

/// Releases an IP the provider still reports, then re-checks its absence.
async fn release_present_ip<P: CleanupProvider>(
    provider: &P,
    resource: &ResourceRef,
    acc: &mut CleanupAccumulator,
) {
    if let Err(error) = provider.delete_ip(resource.zone(), resource.id()).await
        && !matches!(error, ScalewayBackendError::NotFound { .. })
    {
        acc.add(resource.clone(), format!("release failed: {error}"));
        return;
    }
    match provider.ip_presence(resource, &acc.project_id).await {
        Ok(Presence::ConfirmedAbsent) => acc.removed(resource.clone()),
        Ok(Presence::Present(_)) => {
            acc.add(resource.clone(), "ip is still present after release");
        }
        Err(error) => acc.add(resource.clone(), error.to_string()),
    }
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
