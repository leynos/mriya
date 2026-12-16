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
        classify_unrecorded_volume,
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
    /// An unrecorded *volume* stays `Borrowed`, because it may be a user's,
    /// attached after mriya read the server.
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
    /// Index `"0"` is the boot volume created with the server, so a journal
    /// that lost the root entry — for example a crash between recording the
    /// server and its root — still treats it as owned and deletes it. Any
    /// other unrecorded volume stays borrowed: it may have been attached by
    /// the user after Mriya read the server.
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
        for (index, volume) in volumes {
            self.record_unrecorded_volume(
                ledger,
                AttachedVolume {
                    volume,
                    zone: &zone,
                    index,
                },
            )
            .await?;
        }
        Ok(())
    }

    /// Records one unrecorded volume with the disposition its index implies.
    ///
    /// The root at index `"0"` is owned, and every other attachment is
    /// borrowed. Both are recorded under the API family that owns them, which
    /// is resolved first: an omitted `volume_type` is not evidence that the
    /// Instances API owns the volume, and a record under the wrong family
    /// would later delete or verify through an API that cannot see it.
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
        } = attached;
        if recorded_volume(ledger, &volume.id).is_some() {
            return Ok(());
        }
        // The adapter supplies the provider facts — which slot the volume
        // occupies and whether it is the allocation's root — and the domain
        // policy decides the disposition.
        let role = volume_role(index);
        let is_root = role == VolumeRole::AllocationRoot;
        let family = self.volume_family(zone, volume).await?;
        let resource = ResourceRef::new(volume_kind(family), volume.id.as_str(), zone)
            .with_storage_family(family);
        let disposition = classify_unrecorded_volume(role, is_root);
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
