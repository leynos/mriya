//! Resolution and checking of a configured cache volume's storage family.
//!
//! The server's root family decides what the attach PATCH declares, but it is
//! not evidence of the cache's own family. An identifier belongs to exactly one
//! provider API family, so both APIs are asked before anything is recorded or
//! sent. Recording a guessed family would leave cleanup verifying the wrong
//! API and either report an untouched cache as missing or act on an unrelated
//! volume from the other namespace.

use super::models::Presence;
use crate::{
    boot_volume::{BootVolumeType, RootVolume},
    ownership::{ResourceRef, StorageFamily},
    scaleway::{ScalewayBackendError, ports::ProviderReads},
};

/// Resolves the storage family that actually owns `volume_id`.
///
/// The Instances API and the Block Storage API use different identifier
/// namespaces, so exactly one of them must report the volume. Both reads
/// are identity-checked and scoped to `project_id`, and an omitted scope
/// field is accepted as elsewhere.
///
/// # Errors
///
/// Returns the provider failure that prevented a read,
/// [`ScalewayBackendError::VolumeNotFound`] when neither API reports the
/// identifier, and [`ScalewayBackendError::Provider`] when both do, the
/// Instances API row is not an SBS volume, and the family therefore cannot
/// be proven.
///
/// For example, an Instances API volume yields
/// [`StorageFamily::Instance`] while a Block Storage identifier yields
/// [`StorageFamily::Block`].
pub(in crate::scaleway) async fn resolve_cache_family<R: ProviderReads>(
    reads: &R,
    volume_id: &str,
    zone: &str,
    project_id: &str,
) -> Result<StorageFamily, ScalewayBackendError> {
    resolve_family_or_absence(reads, volume_id, zone, project_id)
        .await?
        .map_or_else(
            || {
                Err(ScalewayBackendError::VolumeNotFound {
                    volume_id: volume_id.to_owned(),
                    zone: zone.to_owned(),
                })
            },
            Ok,
        )
}

/// Resolves the family that owns `volume_id`, or confirms its absence.
///
/// Both identity- and scope-checked presence reads must succeed before the
/// result is accepted. `Ok(None)` means both APIs confirmed the volume absent
/// through their listings; any failed read or contradicting representation is
/// returned as an error so the caller leaves the allocation unresolved rather
/// than guessing a family from one API's response.
///
/// # Errors
///
/// Returns the provider failure that prevented either presence read, or a
/// provider error when overlapping API representations cannot prove one family.
///
/// For example, an Instances API volume yields
/// `Ok(Some(StorageFamily::Instance))`, a Block Storage identifier yields
/// `Ok(Some(StorageFamily::Block))`, and two confirmed absences yield
/// `Ok(None)`.
pub(in crate::scaleway) async fn resolve_family_or_absence<R: ProviderReads>(
    reads: &R,
    volume_id: &str,
    zone: &str,
    project_id: &str,
) -> Result<Option<StorageFamily>, ScalewayBackendError> {
    let instance_presence = reads
        .instance_volume_presence(&ResourceRef::instance_volume(volume_id, zone), project_id)
        .await?;
    let block_presence = reads
        .block_volume_presence(&ResourceRef::block_volume(volume_id, zone), project_id)
        .await?;
    match (instance_presence, block_presence) {
        (Presence::Present(_), Presence::ConfirmedAbsent) => Ok(Some(StorageFamily::Instance)),
        (Presence::ConfirmedAbsent, Presence::Present(_)) => Ok(Some(StorageFamily::Block)),
        (Presence::ConfirmedAbsent, Presence::ConfirmedAbsent) => Ok(None),
        // The Instances API lists SBS volumes too, so a row reporting an
        // `sbs_volume` type agrees with the Block Storage read rather than
        // contradicting it. Any other type reported by both APIs leaves
        // the owning family unproven.
        (Presence::Present(instance_volume), Presence::Present(_))
            if instance_volume.storage_family() == StorageFamily::Block =>
        {
            Ok(Some(StorageFamily::Block))
        }
        (Presence::Present(_), Presence::Present(_)) => Err(ScalewayBackendError::Provider {
            message: format!(
                concat!(
                    "volume {volume_id} is reported by both the Instances and Block ",
                    "Storage APIs in zone {zone}; its storage family cannot be proven",
                ),
                volume_id = volume_id,
                zone = zone,
            ),
        }),
    }
}

/// Returns the storage family the server's root volume requires.
pub(in crate::scaleway) const fn root_family(root: &RootVolume) -> StorageFamily {
    match root.volume_type {
        BootVolumeType::Sbs => StorageFamily::Block,
        BootVolumeType::Local => StorageFamily::Instance,
    }
}

/// Rejects a cache whose provider family contradicts the server's root family.
///
/// A server accepts only volumes from its own family. Sending a PATCH with the
/// wrong family declaration would be rejected, and recording it beforehand
/// would leave cleanup checking an API that does not own the volume.
///
/// # Errors
///
/// Returns [`ScalewayBackendError::Validation`] naming both families when they
/// disagree.
pub(in crate::scaleway) fn ensure_family_matches(
    volume_id: &str,
    required: StorageFamily,
    proven: StorageFamily,
) -> Result<(), ScalewayBackendError> {
    if required == proven {
        return Ok(());
    }
    Err(ScalewayBackendError::Validation(format!(
        "cache volume {volume_id} is a {proven} volume, but the server's root volume \
         requires the {required} family; attach a cache volume from the same storage family",
        proven = family_label(proven),
        required = family_label(required),
    )))
}

/// Rejects a journal record whose family contradicts the provider's answer.
///
/// The journal decides which API cleanup later reads, so a stale or wrong entry
/// would make the verification report the cache missing or touch an unrelated
/// volume. The attach therefore refuses when the recorded family cannot be
/// reconciled with the provider.
///
/// # Errors
///
/// Returns [`ScalewayBackendError::Provider`] naming both families when they
/// disagree.
pub(in crate::scaleway) fn ensure_recorded_family(
    volume_id: &str,
    recorded: StorageFamily,
    proven: StorageFamily,
) -> Result<(), ScalewayBackendError> {
    if recorded == proven {
        return Ok(());
    }
    Err(ScalewayBackendError::Provider {
        message: format!(
            "cache volume {volume_id} is recorded as a {recorded} volume, but the provider \
             reports it as {proven}; the journal cannot be used to verify it",
            recorded = family_label(recorded),
            proven = family_label(proven),
        ),
    })
}

/// Returns a human label for a storage family.
const fn family_label(family: StorageFamily) -> &'static str {
    match family {
        StorageFamily::Instance => "Instances API",
        StorageFamily::Block => "Block Storage API",
    }
}
