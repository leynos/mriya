//! Classification of resources an owned server reports that the ledger never
//! saw, and helpers for the disposition cleanup reads back.
//!
//! This runs at cleanup, after the server has been refreshed. A resource
//! already recorded keeps its disposition: an owned allocation is never
//! downgraded, and a retained cache volume stays retained.

use super::volume_ref;
use crate::{
    ownership::{Disposition, LedgerPersistError, ResourceKind, ResourceLedger, ResourceRef},
    scaleway::lifecycle::models::{ServerModel, VolumeModel},
};

/// Records resources an owned server reports that the ledger never saw.
///
/// An unrecorded *dynamic* public IP on a run-owned server is recorded as
/// `Owned`: mriya only ever creates servers with a routed dynamic address, so
/// such an address was allocated for this run, and it can appear after the
/// single post-power-on refresh. Recording it as borrowed would leak it.
/// An unrecorded *static* IP is recorded as `Borrowed`: a pre-existing address
/// attached after creation is the user's, and requesting a dynamic address at
/// creation does not establish ownership of every address attached later.
/// An unrecorded *volume* stays `Borrowed`: it may be a user's, attached after
/// mriya read the server.
pub(in crate::scaleway) fn classify_unrecorded(
    server: &ServerModel,
    ledger: &ResourceLedger,
) -> Result<(), LedgerPersistError> {
    record_unrecorded_volumes(server, ledger)?;
    record_unrecorded_ips(server, ledger)
}

/// Records every volume the ledger has not seen.
///
/// Index `"0"` is the boot volume created with the server, so a journal that
/// lost the root entry — for example a crash between recording the server and
/// its root — still treats it as owned and deletes it. Any other unrecorded
/// volume stays borrowed: it may have been attached by the user after Mriya
/// read the server.
fn record_unrecorded_volumes(
    server: &ServerModel,
    ledger: &ResourceLedger,
) -> Result<(), LedgerPersistError> {
    // A response without an attachment map reports no volumes to classify;
    // the teardown read that follows refuses to treat that as detached.
    let Some(volumes) = server.volumes.as_ref() else {
        return Ok(());
    };
    let zone = ledger.scope().zone;
    for (index, volume) in volumes {
        record_unrecorded_volume(ledger, volume, &zone, index)?;
    }
    Ok(())
}

/// Records one unrecorded volume with the disposition its index implies.
fn record_unrecorded_volume(
    ledger: &ResourceLedger,
    volume: &VolumeModel,
    zone: &str,
    index: &str,
) -> Result<(), LedgerPersistError> {
    let resource = volume_ref(volume, zone);
    if ledger.find(resource.kind(), resource.id()).is_some() {
        return Ok(());
    }
    let disposition = if index == "0" {
        Disposition::Owned
    } else {
        Disposition::Borrowed
    };
    ledger
        .record_durable(resource, disposition)
        .map_err(|error| LedgerPersistError::new(error.to_string()))
}

/// Records every public IP the ledger has not seen, by allocation ownership.
fn record_unrecorded_ips(
    server: &ServerModel,
    ledger: &ResourceLedger,
) -> Result<(), LedgerPersistError> {
    let zone = ledger.scope().zone;
    for ip in server.ip_allocations() {
        if ledger.find(ResourceKind::PublicIp, &ip.id).is_some() {
            continue;
        }
        // A dynamic address was allocated with the run's server; a static one
        // may have been attached later from the user's pool.
        let disposition = if ip.dynamic {
            Disposition::Owned
        } else {
            Disposition::Borrowed
        };
        ledger
            .record_durable(
                ResourceRef::public_ip(&ip.id, &zone, ip.dynamic),
                disposition,
            )
            .map_err(|error| LedgerPersistError::new(error.to_string()))?;
    }
    Ok(())
}

/// Returns the disposition recorded for an attached volume.
pub(in crate::scaleway) fn disposition_of(
    ledger: &ResourceLedger,
    volume: &VolumeModel,
    zone: &str,
) -> Option<Disposition> {
    let resource = volume_ref(volume, zone);
    ledger
        .find(resource.kind(), resource.id())
        .map(|entry| entry.disposition)
}

/// Reports whether the ledger confirms the run owns `volume`.
///
/// Only an `Owned` entry is confirmation. A retained, borrowed, or unrecorded
/// volume has no such proof, so teardown detaches and preserves it rather than
/// deleting data the run may not have created.
pub(in crate::scaleway) fn is_confirmed_owned(
    ledger: &ResourceLedger,
    volume: &VolumeModel,
    zone: &str,
) -> bool {
    matches!(
        disposition_of(ledger, volume, zone),
        Some(Disposition::Owned)
    )
}
