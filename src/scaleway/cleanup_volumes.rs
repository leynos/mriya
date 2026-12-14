//! Volume deletion for ownership-aware cleanup.
//!
//! Volumes are removed after their server, so a local volume is no longer
//! attached. A Block Storage volume can still report `in_use` for a moment
//! after the server goes, so it is given a bounded wait before deletion, and
//! a volume that stays in use is reported as a residual rather than retried
//! forever.
//!
//! Deletion of an owned volume competes with `mriya init` recording a cache
//! volume in configuration. Each deletion takes the cross-process guard that
//! `ConfigStore::write_volume_id` holds and re-reads
//! the effective configured ID under it, so a volume the operator configured
//! while recovery ran is promoted to retained instead of deleted.

use mockable::Env as _;

use crate::{
    config_store::{ConfigStore, ConfigStoreError, ConfigWriter},
    init_composition::VOLUME_ID_ENV_VAR,
    ownership::{Disposition, ResourceKind, ResourceLedger, ResourceRef},
    scaleway::{
        ScalewayBackend,
        ScalewayBackendError,
        cleanup_support::{CleanupAccumulator, VolumeState, owned_ids},
    },
};

impl ScalewayBackend {
    /// Deletes every owned volume, waiting for block volumes to leave use.
    pub(super) async fn clean_owned_volumes(
        &self,
        ledger: &ResourceLedger,
        acc: &mut CleanupAccumulator,
    ) {
        let volumes = owned_ids(ledger, ResourceKind::InstanceVolume)
            .into_iter()
            .chain(owned_ids(ledger, ResourceKind::BlockVolume));
        for resource in volumes {
            self.delete_owned_volume(&resource, ledger, acc).await;
        }
    }

    /// Deletes one owned volume and verifies its absence.
    async fn delete_owned_volume(
        &self,
        resource: &ResourceRef,
        ledger: &ResourceLedger,
        acc: &mut CleanupAccumulator,
    ) {
        match self.volume_state(resource, &acc.project_id).await {
            Ok(VolumeState::Absent) => acc.removed(resource.clone()),
            // A block volume released with its server can take a moment to
            // leave `in_use`, so it gets a bounded wait; a local volume keeps
            // its attached state instead, because deleting it while attached
            // is rejected.
            Ok(VolumeState::AttachedTo(_)) if resource.kind() == ResourceKind::BlockVolume => {
                if let Err(error) = self.wait_for_block_volume_idle(resource).await {
                    acc.add(resource.clone(), error.to_string());
                    return;
                }
                self.delete_and_verify_volume(resource, ledger, acc).await;
            }
            Ok(VolumeState::AttachedTo(server)) => {
                acc.add(
                    resource.clone(),
                    format!("still attached to server {server}"),
                );
            }
            Ok(VolumeState::Detached) => {
                if resource.kind() == ResourceKind::BlockVolume
                    && let Err(error) = self.wait_for_block_volume_idle(resource).await
                {
                    acc.add(resource.clone(), error.to_string());
                    return;
                }
                self.delete_and_verify_volume(resource, ledger, acc).await;
            }
            Err(error) => acc.add(resource.clone(), error.to_string()),
        }
    }

    /// Deletes a detached owned volume and confirms it is gone, unless
    /// configuration now names it as the cache.
    ///
    /// The configuration guard is held across the check and the delete
    /// request, so a concurrent `write_volume_id` either completes before the
    /// check or waits until the request was sent.
    async fn delete_and_verify_volume(
        &self,
        resource: &ResourceRef,
        ledger: &ResourceLedger,
        acc: &mut CleanupAccumulator,
    ) {
        let guard = match ConfigStore::new().lock_volume_config() {
            Ok(guard) => guard,
            Err(error) => {
                acc.add(
                    resource.clone(),
                    format!("configuration lock unavailable: {error}"),
                );
                return;
            }
        };
        match effective_volume_id() {
            Ok(Some(configured)) if configured.trim() == resource.id().trim() => {
                // The operator configured this volume while cleanup ran, so
                // cleanup must detach and preserve it instead of deleting it.
                let _promotion =
                    ledger.promote(resource.kind(), resource.id(), Disposition::Retained);
                return;
            }
            Ok(_) => {}
            Err(error) => {
                acc.add(
                    resource.clone(),
                    format!("the configured volume could not be checked: {error}"),
                );
                return;
            }
        }

        let deleted = match resource.kind() {
            ResourceKind::BlockVolume => self.delete_block_volume(resource).await,
            _ => self.delete_instance_volume(resource).await,
        };
        drop(guard);

        if let Err(error) = deleted
            && !matches!(error, ScalewayBackendError::NotFound { .. })
        {
            acc.add(resource.clone(), format!("delete failed: {error}"));
            return;
        }

        match self.volume_state(resource, &acc.project_id).await {
            Ok(VolumeState::Absent) => acc.removed(resource.clone()),
            Ok(_) => acc.add(resource.clone(), "volume is still present after deletion"),
            Err(error) => acc.add(resource.clone(), error.to_string()),
        }
    }
}

/// Returns the cache volume the run would select right now.
///
/// Environment overrides the file, matching the configuration precedence the
/// run uses. A file that cannot be read is an error rather than an empty
/// value: deleting a volume that might be configured is worse than keeping it
/// for a later recovery.
fn effective_volume_id() -> Result<Option<String>, String> {
    let from_environment = mockable::DefaultEnv
        .string(VOLUME_ID_ENV_VAR)
        .filter(|volume_id| !volume_id.trim().is_empty());
    if from_environment.is_some() {
        return Ok(from_environment);
    }
    match ConfigStore::new().current_volume_id() {
        Ok(volume_id) => Ok(volume_id),
        // No TOML candidate at all proves no file configuration exists.
        Err(ConfigStoreError::NoCandidates) => Ok(None),
        Err(error) => Err(error.to_string()),
    }
}
