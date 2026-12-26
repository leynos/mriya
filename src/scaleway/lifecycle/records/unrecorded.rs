//! Classification of resources an owned server reports that the ledger never
//! saw, and helpers for the disposition cleanup reads back.
//!
//! Classification plans the records without writing the ledger; the explicit
//! [`record_unrecorded`] command persists them with the journal.
//!
//! This runs at cleanup, after the server has been refreshed. A resource
//! already recorded keeps its disposition: an owned allocation is never
//! downgraded, and a retained cache volume stays retained.
//!
//! Every unrecorded volume's family is resolved before it is recorded. The
//! Instances API can omit `volume_type` for an SBS volume, and recording it as
//! an Instances API volume would either delete through an API that does not
//! own it, leaving the Block Storage volume allocated without an error, or
//! verify it through that API and report a volume that still exists as
//! missing. An unresolved family is therefore an error for any attachment, not
//! just the root.

use thiserror::Error;

use super::{recorded_volume, volume_kind, volume_model_family};
use crate::{
    ownership::{
        AllocationScope,
        Disposition,
        LedgerPersistError,
        ResourceKind,
        ResourceLedger,
        ResourceRef,
        StorageFamily,
        VolumeRole,
        classify_unrecorded_ip,
        classify_unrecorded_volume,
        is_proven_allocation_root,
    },
    scaleway::{
        lifecycle::models::{ServerModel, VolumeModel},
        ports::ProviderReads,
    },
};

/// One volume a refreshed server reports, with the scope it is recorded in.
///
/// Grouping these keeps the recording helper's signature small and makes the
/// three values that decide a record's identity read as one input.
struct AttachedVolume<'a> {
    /// The volume object the provider reported.
    volume: &'a VolumeModel,
    /// Zone the ledger is scoped to.
    zone: &'a str,
    /// Index the volume is attached at; `"0"` is the boot volume.
    index: &'a str,
}

/// Why recording a refreshed server's allocation could not be completed.
#[derive(Debug, Error)]
pub(in crate::scaleway) enum ClassifyError {
    /// The journal could not persist the record.
    #[error(transparent)]
    Persist(#[from] LedgerPersistError),
    /// A volume's storage family could not be resolved, so the volume cannot
    /// be recorded under the API that owns it.
    #[error("volume {volume_id} storage family could not be resolved: {reason}")]
    Family {
        /// Identifier of the volume that could not be placed.
        volume_id: String,
        /// Why the family lookup could not decide.
        reason: String,
    },
}

/// Resources an owned server reports that the ledger has not seen.
#[derive(Debug, Default, Eq, PartialEq)]
pub(in crate::scaleway) struct UnrecordedRecords {
    /// Planned records in the order the provider reported them.
    entries: Vec<(ResourceRef, Disposition)>,
}

impl UnrecordedRecords {
    /// Returns the planned `(resource, disposition)` pairs.
    #[cfg(test)]
    #[must_use]
    pub(in crate::scaleway) fn entries(&self) -> &[(ResourceRef, Disposition)] { &self.entries }

    /// Adds one planned record.
    fn push(&mut self, resource: ResourceRef, disposition: Disposition) {
        self.entries.push((resource, disposition));
    }
}

/// Plans records for resources an owned server reports that the ledger never
/// saw.
///
/// This is a read-only classification: it may ask the provider which storage
/// API owns an attachment, but it neither mutates the ledger nor writes the
/// journal. Pass the returned plan to [`record_unrecorded`] to persist it.
///
/// An unrecorded *dynamic* public IP on a run-owned server is planned as
/// `Owned`: mriya only ever creates servers with a routed dynamic address,
/// so such an address was allocated for this run, and it can appear after
/// the single post-power-on refresh. Recording it as borrowed would leak
/// it. An unrecorded *static* IP is planned as `Borrowed`: a pre-existing
/// address attached after creation is the user's, and requesting a dynamic
/// address at creation does not establish ownership of every address
/// attached later.
///
/// An unrecorded *volume* is owned only when create-time evidence proves
/// it is this run's allocation root; every other unrecorded volume is
/// `Borrowed`, because it may be a user's, attached after mriya read the
/// server. A volume matching a recorded create-reported root identifier is
/// owned even when its own entry was lost; without that evidence the volume
/// stays borrowed and is preserved.
///
/// # Errors
///
/// Returns [`ClassifyError::Family`] when an unrecorded volume cannot be
/// placed under either API.
pub(in crate::scaleway) async fn classify_unrecorded<R: ProviderReads>(
    reads: &R,
    server: &ServerModel,
    ledger: &ResourceLedger,
) -> Result<UnrecordedRecords, ClassifyError> {
    let mut records = UnrecordedRecords::default();
    collect_unrecorded_volumes(reads, server, ledger, &mut records).await?;
    collect_unrecorded_ips(server, ledger, &mut records);
    Ok(records)
}

/// Persists the records [`classify_unrecorded`] planned.
///
/// This is the explicit command that writes the journal; callers choose when
/// the plan becomes durable.
///
/// # Errors
///
/// Returns [`ClassifyError::Persist`] when a record cannot be written.
pub(in crate::scaleway) fn record_unrecorded(
    ledger: &ResourceLedger,
    records: UnrecordedRecords,
) -> Result<(), ClassifyError> {
    for (resource, disposition) in records.entries {
        ledger
            .record_durable(resource, disposition)
            .map_err(|error| ClassifyError::Persist(LedgerPersistError::new(error.to_string())))?;
    }
    Ok(())
}

/// Plans every volume the ledger has not seen.
///
/// A volume that matches the create-reported root identifier this run
/// recorded is owned even when its own entry was lost. A journal without
/// that evidence treats every unrecorded volume as borrowed: the allocation
/// tag on the server cannot prove which volume now occupies slot `"0"`, so
/// the attachment is preserved rather than risking a user's volume.
async fn collect_unrecorded_volumes<R: ProviderReads>(
    reads: &R,
    server: &ServerModel,
    ledger: &ResourceLedger,
    records: &mut UnrecordedRecords,
) -> Result<(), ClassifyError> {
    // A response without an attachment map reports no volumes to
    // classify; the teardown read that follows refuses to treat that as
    // detached.
    let Some(volumes) = server.volumes.as_ref() else {
        return Ok(());
    };
    let zone = ledger.scope().zone;
    for (index, volume) in volumes {
        plan_unrecorded_volume(
            reads,
            ledger,
            AttachedVolume {
                volume,
                zone: &zone,
                index,
            },
            records,
        )
        .await?;
    }
    Ok(())
}

/// Plans one unrecorded volume with the disposition the domain policy
/// returns.
///
/// Ownership requires the root identifier the create response reported, so
/// a different volume placed in slot `"0"` later is borrowed. Without that
/// create-time evidence every unrecorded volume is borrowed. Both paths
/// resolve the API family that owns the volume first: an omitted
/// `volume_type` is not evidence that the Instances API owns the volume,
/// and a record under the wrong family would later delete or verify
/// through an API that cannot see it.
///
/// A volume present in memory but absent from the last durable snapshot is
/// planned again with its existing disposition. A failed journal write must
/// not let a retry skip the record and delete the server while the volume's
/// identifier is still missing from the journal.
///
/// An unresolved family is an error for every attachment, so the caller
/// stops before acting on the server. Not recording the volume would leave
/// a refreshed root unknown to the ledger, and recording it under a guess
/// is what this resolution exists to prevent.
async fn plan_unrecorded_volume<R: ProviderReads>(
    reads: &R,
    ledger: &ResourceLedger,
    attached: AttachedVolume<'_>,
    records: &mut UnrecordedRecords,
) -> Result<(), ClassifyError> {
    let AttachedVolume {
        volume,
        zone,
        index,
    } = attached;
    if let Some(entry) = recorded_volume(ledger, &volume.id) {
        if ledger.durable_volume(&volume.id).as_ref() != Some(&entry) {
            records.push(entry.resource, entry.disposition);
        }
        return Ok(());
    }
    // The adapter supplies the provider facts — the attachment slot and the
    // create-reported root identifier — and the domain policy decides the
    // disposition. Without create-time evidence the volume is borrowed.
    let role = volume_role(index);
    let disposition = classify_unrecorded_volume(
        role,
        is_proven_allocation_root(role, ledger.reported_root_id().as_deref(), &volume.id),
    );
    let scope = ledger.scope();
    let family = volume_family(reads, &scope, volume).await?;
    let resource =
        ResourceRef::new(volume_kind(family), volume.id.as_str(), zone).with_storage_family(family);
    records.push(resource, disposition);
    Ok(())
}

/// Resolves the family an unrecorded attachment must be recorded under.
///
/// # Errors
///
/// Returns [`ClassifyError::Family`] when the family cannot be decided.
async fn volume_family<R: ProviderReads>(
    reads: &R,
    scope: &AllocationScope,
    volume: &VolumeModel,
) -> Result<StorageFamily, ClassifyError> {
    volume_model_family(reads, scope, volume)
        .await
        .map_err(|reason| ClassifyError::Family {
            volume_id: volume.id.clone(),
            reason,
        })
}

/// Plans every public IP the ledger has not durably recorded, by allocation
/// ownership.
///
/// An address present only in memory is planned again with the disposition the
/// ledger already holds, so a failed write is retried rather than skipped.
fn collect_unrecorded_ips(
    server: &ServerModel,
    ledger: &ResourceLedger,
    records: &mut UnrecordedRecords,
) {
    let zone = ledger.scope().zone;
    for ip in server.ip_allocations() {
        if let Some(entry) = ledger.find(ResourceKind::PublicIp, &ip.id) {
            if ledger
                .durable_entry(ResourceKind::PublicIp, &ip.id)
                .as_ref()
                != Some(&entry)
            {
                records.push(entry.resource, entry.disposition);
            }
            continue;
        }
        // The adapter supplies the provider facts; the domain policy decides
        // whether a dynamic address attached to this run's server is owned.
        let disposition = classify_unrecorded_ip(ip.dynamic, true);
        records.push(
            ResourceRef::public_ip(&ip.id, &zone, ip.dynamic),
            disposition,
        );
    }
}

/// Translates a provider attachment index into a volume role.
///
/// The Instances API reports the boot volume at index `"0"`; every other
/// index is an additional attachment. This mapping is the adapter's whole
/// contribution to the ownership decision.
fn volume_role(index: &str) -> VolumeRole {
    if index == "0" {
        VolumeRole::AllocationRoot
    } else {
        VolumeRole::Additional
    }
}

/// Returns the disposition recorded for an attached volume.
///
/// Both volume families are searched, because a response can omit
/// `volume_type` for a volume the ledger already recorded under the API that
/// owns it.
pub(in crate::scaleway) fn disposition_of(
    ledger: &ResourceLedger,
    volume: &VolumeModel,
    _zone: &str,
) -> Option<Disposition> {
    recorded_volume(ledger, &volume.id).map(|entry| entry.disposition)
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
