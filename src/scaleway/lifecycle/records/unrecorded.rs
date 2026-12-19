//! Classification of resources an owned server reports that the ledger never
//! saw, and helpers for the disposition cleanup reads back.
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

use super::{recorded_volume, volume_kind};
use crate::{
    ownership::{
        Disposition,
        LedgerPersistError,
        ResourceKind,
        ResourceLedger,
        ResourceRef,
        StorageFamily,
        VolumeRole,
        classify_unrecorded_ip,
        classify_unrecorded_root_without_id,
        classify_unrecorded_volume,
        is_proven_allocation_root,
    },
    scaleway::{
        ScalewayBackend,
        lifecycle::models::{ServerModel, VolumeModel},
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
    /// Whether the refreshed server still carries this run's allocation tag.
    server_carries_tag: bool,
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

impl ScalewayBackend {
    /// Records resources an owned server reports that the ledger never saw.
    ///
    /// An unrecorded *dynamic* public IP on a run-owned server is recorded as
    /// `Owned`: mriya only ever creates servers with a routed dynamic address,
    /// so such an address was allocated for this run, and it can appear after
    /// the single post-power-on refresh. Recording it as borrowed would leak
    /// it. An unrecorded *static* IP is recorded as `Borrowed`: a pre-existing
    /// address attached after creation is the user's, and requesting a dynamic
    /// address at creation does not establish ownership of every address
    /// attached later.
    ///
    /// An unrecorded *volume* is owned only when create-time evidence proves
    /// it is this run's allocation root; every other unrecorded volume is
    /// `Borrowed`, because it may be a user's, attached after mriya read the
    /// server. A volume matching a recorded create-reported root identifier is
    /// owned even when its own entry was lost; a journal without that evidence
    /// falls back to the allocation tag on the server.
    ///
    /// # Errors
    ///
    /// Returns [`ClassifyError::Family`] when an unrecorded volume cannot be
    /// placed under either API, and
    /// [`ClassifyError::Persist`] when a record cannot be written.
    pub(in crate::scaleway) async fn classify_unrecorded(
        &self,
        server: &ServerModel,
        ledger: &ResourceLedger,
    ) -> Result<(), ClassifyError> {
        self.record_unrecorded_volumes(server, ledger).await?;
        record_unrecorded_ips(server, ledger)
    }

    /// Records every volume the ledger has not seen.
    ///
    /// A volume that matches the create-reported root identifier this run
    /// recorded is owned even when its own entry was lost. A journal without
    /// that evidence falls back to the allocation-tag rule: the volume at
    /// index `"0"` of a server still carrying this run's tag is the root the
    /// provider created with it. Any other unrecorded volume stays borrowed:
    /// it may have been attached by the user after Mriya read the server.
    async fn record_unrecorded_volumes(
        &self,
        server: &ServerModel,
        ledger: &ResourceLedger,
    ) -> Result<(), ClassifyError> {
        // A response without an attachment map reports no volumes to
        // classify; the teardown read that follows refuses to treat that as
        // detached.
        let Some(volumes) = server.volumes.as_ref() else {
            return Ok(());
        };
        let zone = ledger.scope().zone;
        let server_carries_tag = server.has_tag(ledger.tag().as_str());
        for (index, volume) in volumes {
            self.record_unrecorded_volume(
                ledger,
                AttachedVolume {
                    volume,
                    zone: &zone,
                    index,
                    server_carries_tag,
                },
            )
            .await?;
        }
        Ok(())
    }

    /// Records one unrecorded volume with the disposition the domain policy
    /// returns.
    ///
    /// When the ledger recorded the root identifier the create response
    /// reported, ownership requires that same identifier, so a different
    /// volume placed in slot `"0"` later is borrowed. A journal without that
    /// create-time evidence falls back to the allocation-tag rule. Both paths
    /// resolve the API family that owns the volume first: an omitted
    /// `volume_type` is not evidence that the Instances API owns the volume,
    /// and a record under the wrong family would later delete or verify
    /// through an API that cannot see it.
    ///
    /// An unresolved family is an error for every attachment, so the caller
    /// stops before acting on the server. Not recording the volume would leave
    /// a refreshed root unknown to the ledger, and recording it under a guess
    /// is what this resolution exists to prevent.
    async fn record_unrecorded_volume(
        &self,
        ledger: &ResourceLedger,
        attached: AttachedVolume<'_>,
    ) -> Result<(), ClassifyError> {
        let AttachedVolume {
            volume,
            zone,
            index,
            server_carries_tag,
        } = attached;
        if recorded_volume(ledger, &volume.id).is_some() {
            return Ok(());
        }
        // The adapter supplies the provider facts — the attachment slot, the
        // create-reported root identifier, and whether the server carries this
        // run's tag — and the domain policy decides the disposition.
        let role = volume_role(index);
        let disposition = ledger.reported_root_id().map_or_else(
            || classify_unrecorded_root_without_id(role, server_carries_tag),
            |reported_root_id| {
                classify_unrecorded_volume(
                    role,
                    is_proven_allocation_root(role, Some(reported_root_id.as_str()), &volume.id),
                )
            },
        );
        let family = self.volume_family(zone, volume).await?;
        let resource = ResourceRef::new(volume_kind(family), volume.id.as_str(), zone)
            .with_storage_family(family);
        ledger
            .record_durable(resource, disposition)
            .map_err(|error| ClassifyError::Persist(LedgerPersistError::new(error.to_string())))
    }

    /// Resolves the family an unrecorded attachment must be recorded under.
    ///
    /// # Errors
    ///
    /// Returns [`ClassifyError::Family`] when the family cannot be decided.
    async fn volume_family(
        &self,
        zone: &str,
        volume: &VolumeModel,
    ) -> Result<StorageFamily, ClassifyError> {
        self.volume_model_family(zone, volume)
            .await
            .map_err(|reason| ClassifyError::Family {
                volume_id: volume.id.clone(),
                reason,
            })
    }
}

/// Records every public IP the ledger has not seen, by allocation ownership.
fn record_unrecorded_ips(
    server: &ServerModel,
    ledger: &ResourceLedger,
) -> Result<(), ClassifyError> {
    let zone = ledger.scope().zone;
    for ip in server.ip_allocations() {
        if ledger.find(ResourceKind::PublicIp, &ip.id).is_some() {
            continue;
        }
        // The adapter supplies the provider facts; the domain policy decides
        // whether a dynamic address attached to this run's server is owned.
        let disposition = classify_unrecorded_ip(ip.dynamic, true);
        ledger
            .record_durable(
                ResourceRef::public_ip(&ip.id, &zone, ip.dynamic),
                disposition,
            )
            .map_err(|error| ClassifyError::Persist(LedgerPersistError::new(error.to_string())))?;
    }
    Ok(())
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
