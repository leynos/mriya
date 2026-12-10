//! Resolution and checking of a configured cache volume's storage family.
//!
//! The server's root family decides what the attach PATCH declares, but it is
//! not evidence of the cache's own family. An identifier belongs to exactly one
//! provider API family, so both APIs are asked before anything is recorded or
//! sent. Recording a guessed family would leave cleanup verifying the wrong
//! API and either report an untouched cache as missing or act on an unrelated
//! volume from the other namespace.

use crate::{
    boot_volume::{BootVolumeType, RootVolume},
    ownership::{ResourceRef, StorageFamily},
    scaleway::{ScalewayBackend, ScalewayBackendError},
};

impl ScalewayBackend {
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
    /// identifier, and [`ScalewayBackendError::Provider`] when both do and the
    /// family therefore cannot be proven.
    ///
    /// For example, an Instances API volume yields
    /// [`StorageFamily::Instance`] while a Block Storage identifier yields
    /// [`StorageFamily::Block`].
    pub(in crate::scaleway) async fn resolve_cache_family(
        &self,
        volume_id: &str,
        zone: &str,
        project_id: &str,
    ) -> Result<StorageFamily, ScalewayBackendError> {
        let instance = self
            .instance_volume_presence(&ResourceRef::instance_volume(volume_id, zone), project_id)
            .await?;
        let block = self
            .block_volume_presence(&ResourceRef::block_volume(volume_id, zone), project_id)
            .await?;
        match (instance.is_absent(), block.is_absent()) {
            (false, true) => Ok(StorageFamily::Instance),
            (true, false) => Ok(StorageFamily::Block),
            (true, true) => Err(ScalewayBackendError::VolumeNotFound {
                volume_id: volume_id.to_owned(),
                zone: zone.to_owned(),
            }),
            (false, false) => Err(ScalewayBackendError::Provider {
                message: format!(
                    "volume {volume_id} is reported by both the Instances and Block Storage \
                     APIs in zone {zone}; its storage family cannot be proven"
                ),
            }),
        }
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
