//! Recording provider allocations, classifying unrecorded attachments, and
//! resolving the API family of a configured cache volume.
//!
//! Creation records everything the provider created with the server as owned.
//! Cleanup refreshes the server first and marks anything the ledger has never
//! seen as borrowed, so an attachment mriya did not create is detached and
//! preserved rather than deleted.

use super::{
    create::{CreatedServer, reported_volume_type},
    models::{ServerModel, VolumeModel},
};
use crate::{
    ownership::{
        Disposition,
        LedgerPersistError,
        ResourceKind,
        ResourceLedger,
        ResourceRef,
        StorageFamily,
    },
    scaleway::ScalewayBackend,
};

impl ScalewayBackend {
    /// Records a configured cache volume as retained before it is attached.
    ///
    /// A volume the ledger already knows keeps its disposition: `mriya init`
    /// records its new volume as owned so a failure before formatting still
    /// deletes it. A volume the caller only borrowed from configuration is
    /// recorded with the family its server's root proves: the provider accepts
    /// only volumes from the same storage family on one server, so no lookup is
    /// needed to know which API must later detach and preserve it.
    ///
    /// # Errors
    ///
    /// Returns the journal failure that prevented the record from being made
    /// durable.
    pub(in crate::scaleway) fn record_configured_cache(
        volume_id: &str,
        zone: &str,
        family: StorageFamily,
        ledger: &ResourceLedger,
    ) -> Result<StorageFamily, LedgerPersistError> {
        if let Some(entry) = ledger
            .find(ResourceKind::InstanceVolume, volume_id)
            .or_else(|| ledger.find(ResourceKind::BlockVolume, volume_id))
        {
            return Ok(match entry.resource.kind() {
                ResourceKind::BlockVolume => StorageFamily::Block,
                _ => StorageFamily::Instance,
            });
        }

        let kind = match family {
            StorageFamily::Block => ResourceKind::BlockVolume,
            StorageFamily::Instance => ResourceKind::InstanceVolume,
        };
        ledger
            .record_durable(
                ResourceRef::new(kind, volume_id, zone).with_storage_family(family),
                Disposition::Retained,
            )
            .map_err(|error| LedgerPersistError::new(error.to_string()))?;
        Ok(family)
    }
}

/// Builds the reference recorded for `volume` in `zone`.
///
/// The zone comes from the ledger scope rather than the volume object, because
/// some provider responses omit it and a reference without a zone cannot be
/// checked or deleted.
pub(in crate::scaleway) fn volume_ref(volume: &VolumeModel, zone: &str) -> ResourceRef {
    match volume.storage_family() {
        StorageFamily::Block => ResourceRef::block_volume(&volume.id, zone),
        StorageFamily::Instance => ResourceRef::instance_volume(&volume.id, zone),
    }
}

/// Records everything a create response reports as owned.
///
/// This runs as soon as the server exists, before user-data, cache attachment,
/// or power-on can fail, so a crash at any later point leaves a journal that
/// names the server, its root volume, and its routed address. The volume's
/// family decides which API must later delete it; an unreadable or unknown
/// type is recorded as an instance volume, which is where the create response
/// reported it.
pub(in crate::scaleway) fn record_created_server(
    server: &CreatedServer,
    ledger: &ResourceLedger,
) -> Result<(), LedgerPersistError> {
    let zone = ledger.scope().zone;
    let mut resources = vec![ResourceRef::server(&server.id, &zone)];
    if let Ok(Some((_index, volume))) = server.boot_volume()
        && let Some(family) = reported_volume_type(&volume).map(|kind| match kind {
            crate::boot_volume::BootVolumeType::Sbs => StorageFamily::Block,
            crate::boot_volume::BootVolumeType::Local => StorageFamily::Instance,
        })
    {
        let kind = match family {
            StorageFamily::Block => ResourceKind::BlockVolume,
            StorageFamily::Instance => ResourceKind::InstanceVolume,
        };
        resources
            .push(ResourceRef::new(kind, volume.id.as_str(), &zone).with_storage_family(family));
    }
    if let Some(ip) = server.public_ip.as_ref()
        && let Some(id) = ip.id.as_deref()
    {
        // The create requested a routed dynamic address, so an address the
        // response reports was allocated for this run. Recording it before
        // power-on means recovery can release it even if the server is gone.
        resources.push(ResourceRef::public_ip(
            id,
            &zone,
            ip.dynamic.unwrap_or(true),
        ));
    }
    for resource in resources {
        ledger
            .record_durable(resource, Disposition::Owned)
            .map_err(|error| LedgerPersistError::new(error.to_string()))?;
    }
    Ok(())
}

/// Records everything a server was created with as owned.
///
/// The server, its root volume, and every public IP allocated with it are
/// billable resources of this run. The image is recorded separately as
/// borrowed.
pub(in crate::scaleway) fn record_server_creation(server: &ServerModel, ledger: &ResourceLedger) {
    let zone = ledger.scope().zone;
    ledger.record(ResourceRef::server(&server.id, &zone), Disposition::Owned);
    if let Some(root) = server.root_volume() {
        ledger.record(volume_ref(root, &zone), Disposition::Owned);
    }
    for ip in server.ip_allocations() {
        ledger.record(
            ResourceRef::public_ip(&ip.id, &zone, ip.dynamic),
            Disposition::Owned,
        );
    }
}

/// Records resources an owned server reports that the ledger never saw.
///
/// This runs at cleanup, after the server has been refreshed. A resource
/// already recorded keeps its disposition: an owned allocation is never
/// downgraded, and a retained cache volume stays retained.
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
    let zone = ledger.scope().zone;
    for (index, volume) in &server.volumes {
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
