//! Server teardown helpers for ownership-aware cleanup.
//!
//! Each helper acts on one server through the injected provider ports and
//! records every failure in the caller's accumulator so one failed step does
//! not hide another.

use super::{CleanupProvider, TeardownAttempt, teardown::teardown_present_server};
use crate::{
    ownership::{ResourceLedger, ResourceRef},
    scaleway::{
        cleanup_support::CleanupAccumulator,
        lifecycle::{
            models::{Presence, ServerModel},
            records::{classify_unrecorded, record_unrecorded},
        },
    },
};

/// Cleans one owned server, if the provider still has it.
pub(super) async fn clean_owned_server<P: CleanupProvider>(
    provider: &P,
    server_ref: &ResourceRef,
    ledger: &ResourceLedger,
    acc: &mut CleanupAccumulator,
) {
    // A recovered server that could not be written to the journal, or one
    // whose create-time root is unproven, must keep its resources: deleting
    // them would destroy an allocation whose identifiers a later recovery
    // could no longer find. Powering the guest off is still safe because it
    // deletes no volume.
    if acc.is_blocked(server_ref) {
        power_off_blocked_server(provider, server_ref, ledger, acc).await;
        return;
    }
    // Every operation below is scoped to the ledger's zone, so a record
    // from another zone would be read and deleted through the wrong one.
    if server_ref.zone() != ledger.scope().zone {
        acc.add(
            server_ref.clone(),
            format!(
                "recorded in zone {zone}, but the ledger is scoped to {scope}",
                zone = server_ref.zone(),
                scope = ledger.scope().zone
            ),
        );
        return;
    }
    match provider.server_presence(server_ref, &acc.project_id).await {
        Ok(Presence::ConfirmedAbsent) => acc.removed(server_ref.clone()),
        Ok(Presence::Present(server)) => {
            let classified = classify_unrecorded(provider, &server, ledger).await;
            if let Err(error) = classified.and_then(|records| record_unrecorded(ledger, records)) {
                // Deleting the server before its unrecorded root and IPs
                // are durable would lose the only way to rediscover them.
                // The server is named as the residual because its own
                // delete is what must not proceed; an unresolved root
                // records no volume, so the screen text keeps it visible.
                let cause =
                    format!("unrecorded resources could not be recorded before deletion: {error}");
                acc.add(server_ref.clone(), cause);
                return;
            }
            clean_present_server(provider, &server, ledger, acc).await;
        }
        Err(error) => acc.add(server_ref.clone(), error.to_string()),
    }
}

/// Powers off a server whose teardown is blocked, without deleting it.
///
/// Deletion stays blocked while a resource is protected, but a running
/// instance would keep billing. Powering off deletes no attached volume, so
/// it is safe; a presence or power-off failure is reported beside the
/// blocked residual.
async fn power_off_blocked_server<P: CleanupProvider>(
    provider: &P,
    server_ref: &ResourceRef,
    ledger: &ResourceLedger,
    acc: &mut CleanupAccumulator,
) {
    if server_ref.zone() != ledger.scope().zone {
        return;
    }
    if acc.deadline_expired() {
        acc.budget_expired(server_ref.clone());
        return;
    }
    match provider.server_presence(server_ref, &acc.project_id).await {
        Ok(Presence::ConfirmedAbsent) => {}
        Ok(Presence::Present(server)) => {
            if let Err(error) = provider
                .power_off_if_needed(server_ref.zone(), &server.snapshot(), &acc.project_id)
                .await
            {
                acc.add(
                    server_ref.clone(),
                    format!("retained server could not be powered off: {error}"),
                );
            }
        }
        Err(error) => acc.add(
            server_ref.clone(),
            format!("retained server presence could not be checked: {error}"),
        ),
    }
}

/// Powers off, detaches preserved volumes, and deletes a present server.
///
/// A teardown read or detach that answers not found does not prove the
/// server is gone, so absence is confirmed through an identity-checked
/// presence read before anything else. When that read still finds the
/// server, one restart runs the teardown from the verified attachment map
/// the read reports; a second not-found answer is reported as residue
/// rather than retried forever.
pub(super) async fn clean_present_server<P: CleanupProvider>(
    provider: &P,
    server: &ServerModel,
    ledger: &ResourceLedger,
    acc: &mut CleanupAccumulator,
) {
    let zone = ledger.scope().zone;
    let mut current = server.clone();
    let mut has_restarted = false;
    loop {
        if teardown_present_server(provider, &current, ledger, acc).await
            == TeardownAttempt::Finished
        {
            return;
        }
        let server_ref = ResourceRef::server(&current.id, &zone);
        match provider.server_presence(&server_ref, &acc.project_id).await {
            Ok(Presence::ConfirmedAbsent) => {
                acc.removed(server_ref);
                return;
            }
            Ok(Presence::Present(refreshed)) if !has_restarted => {
                has_restarted = true;
                current = refreshed;
            }
            Ok(Presence::Present(_)) => {
                acc.add(
                    server_ref,
                    "server remained present after a not-found teardown read",
                );
                return;
            }
            Err(error) => {
                acc.add(server_ref, error.to_string());
                return;
            }
        }
    }
}
