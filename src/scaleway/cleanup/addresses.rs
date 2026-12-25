//! Public-address retention for ownership-aware cleanup.
//!
//! Cleanup releases every owned public IP except those whose ownership the
//! unaccounted-address guard leaves unproven. A listed identifier is retained,
//! and while an unaccounted entry names no identifier or its count is unknown
//! every owned address is retained, because no owned address can be proven
//! unrelated to it. Each helper acts through the injected provider ports and
//! records every failure in the caller's accumulator.

use super::CleanupProvider;
use crate::{
    ownership::{ResourceKind, ResourceLedger, ResourceRef},
    scaleway::{
        ScalewayBackendError,
        cleanup_support::{CleanupAccumulator, owned_ids},
        lifecycle::models::Presence,
    },
};

/// How the unaccounted-address guard limits release of owned public IPs.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) enum AddressRetention {
    /// No address remains unaccounted, so every owned address may be released.
    Release,
    /// Only the listed identifiers are retained, because each names an
    /// unaccounted entry that may also have been recorded as owned.
    Listed(Vec<String>),
    /// Every owned address is retained, because an unaccounted entry names no
    /// identifier or its count is unknown, so no owned address can be proven
    /// unrelated to it.
    All,
}

/// Derives the address-retention rule from the recorded unaccounted entries.
///
/// A journal written before duplicate metadata was reconciled can carry an
/// address as owned and also list it as unaccounted, so that identifier is
/// retained. A guard-only journal, a malformed address field, or an entry
/// without a usable identifier cannot name the allocation, so every owned
/// address is retained instead of guessing which one is unrelated.
pub(super) fn address_retention(ledger: &ResourceLedger) -> AddressRetention {
    let unaccounted = ledger.unaccounted_public_addresses();
    let has_unidentified = unaccounted.iter().any(|address| address.id().is_none());
    let is_guard_only = unaccounted.is_empty() && ledger.has_unaccounted_public_addresses();
    if has_unidentified || is_guard_only {
        return AddressRetention::All;
    }
    let listed: Vec<String> = unaccounted
        .iter()
        .filter_map(|address| address.id().map(str::to_owned))
        .collect();
    if listed.is_empty() {
        AddressRetention::Release
    } else {
        AddressRetention::Listed(listed)
    }
}

/// Returns the residual cause when `resource` must not be released, if any.
fn retained_address_cause(
    retention: &AddressRetention,
    resource: &ResourceRef,
) -> Option<&'static str> {
    match retention {
        AddressRetention::All => Some(
            "the public address is retained while an unaccounted address is unidentified or its \
             count is unknown",
        ),
        AddressRetention::Listed(ids) if ids.iter().any(|id| id == resource.id()) => {
            Some("the public address is retained while it is listed as unaccounted for")
        }
        AddressRetention::Release | AddressRetention::Listed(_) => None,
    }
}

/// Releases every owned public IP and verifies its absence.
///
/// An address whose identifier is recorded as unaccounted for, and every owned
/// address while an unaccounted entry has no identifier or an unknown count,
/// is retained as residual instead of released: its ownership was never
/// proven, even when an earlier journal also recorded it as owned.
pub(super) async fn clean_owned_ips<P: CleanupProvider>(
    provider: &P,
    ledger: &ResourceLedger,
    acc: &mut CleanupAccumulator,
    retention: &AddressRetention,
) {
    for resource in owned_ids(ledger, ResourceKind::PublicIp) {
        if let Some(cause) = retained_address_cause(retention, &resource) {
            acc.block(resource, cause);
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
