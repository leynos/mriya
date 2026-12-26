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

use crate::{
    config_store::{ConfigStore, ConfigStoreError, ConfigWriter, VolumeConfigLock},
    init_composition::VOLUME_ID_ENV_VAR,
    ownership::{Disposition, ResourceKind, ResourceLedger, ResourceRef},
    scaleway::{
        ScalewayBackendError,
        cleanup::{CleanupProvider, volume_state},
        cleanup_support::{CleanupAccumulator, VolumeState, owned_ids},
    },
};

/// Guard and cache lookup that protect an owned volume from deletion.
///
/// Both facts are read through this port so a test can hold the guard or
/// report the configured cache without touching the process environment or a
/// real configuration file. Production uses [`AmbientProtection`].
pub(super) trait VolumeProtection {
    /// Takes the guard that serializes configuration writes with deletion.
    ///
    /// # Errors
    ///
    /// Returns the configuration-store failure that prevented the guard from
    /// being taken.
    fn lock(&self) -> Result<VolumeConfigLock, ConfigStoreError>;

    /// Returns the cache volume the run would select right now.
    ///
    /// # Errors
    ///
    /// Returns a human-readable message when the configured value cannot be
    /// read, because falling back could delete the volume it names.
    fn effective_volume_id(&self) -> Result<Option<String>, String>;
}

/// Production protection: the process environment and the discovered file.
pub(super) struct AmbientProtection;

/// One owned volume, the ledger that records it, and the protection that
/// guards it.
///
/// The three travel together through the deletion helpers, so a helper's
/// signature stays short and a caller cannot pass a resource with the wrong
/// ledger.
struct VolumeTarget<'a, P: VolumeProtection> {
    /// Volume being deleted.
    resource: &'a ResourceRef,
    /// Ledger that receives a promotion when the volume is configured.
    ledger: &'a ResourceLedger,
    /// Guard and cache lookup protecting the volume.
    protection: &'a P,
}

impl VolumeProtection for AmbientProtection {
    fn lock(&self) -> Result<VolumeConfigLock, ConfigStoreError> {
        ConfigStore::new().lock_volume_config()
    }

    fn effective_volume_id(&self) -> Result<Option<String>, String> { selected_volume_id() }
}

/// Deletes every owned volume, waiting for block volumes to leave use.
pub(super) async fn clean_owned_volumes<P: CleanupProvider>(
    provider: &P,
    ledger: &ResourceLedger,
    acc: &mut CleanupAccumulator,
    protection: &impl VolumeProtection,
) {
    let volumes = owned_ids(ledger, ResourceKind::InstanceVolume)
        .into_iter()
        .chain(owned_ids(ledger, ResourceKind::BlockVolume));
    for resource in volumes {
        let target = VolumeTarget {
            resource: &resource,
            ledger,
            protection,
        };
        delete_owned_volume(provider, target, acc).await;
    }
}

/// Deletes one owned volume and verifies its absence.
async fn delete_owned_volume<P: CleanupProvider>(
    provider: &P,
    target: VolumeTarget<'_, impl VolumeProtection>,
    acc: &mut CleanupAccumulator,
) {
    let resource = target.resource;
    // `ledger` and `protection` stay in `target`, which is handed to the
    // delete step unchanged rather than re-listed here.
    match volume_state(provider, resource, &acc.project_id).await {
        Ok(VolumeState::Absent) => acc.removed(resource.clone()),
        // A block volume released with its server can take a moment to
        // leave `in_use`, so it gets a bounded wait; a local volume keeps
        // its attached state instead, because deleting it while attached
        // is rejected.
        Ok(VolumeState::AttachedTo(_)) if resource.kind() == ResourceKind::BlockVolume => {
            if let Err(error) = provider.wait_for_block_volume_idle(resource).await {
                acc.add(resource.clone(), error.to_string());
                return;
            }
            delete_and_verify_volume(provider, target, acc).await;
        }
        Ok(VolumeState::AttachedTo(server)) => {
            acc.add(
                resource.clone(),
                format!("still attached to server {server}"),
            );
        }
        Ok(VolumeState::Detached) => {
            if resource.kind() == ResourceKind::BlockVolume
                && let Err(error) = provider.wait_for_block_volume_idle(resource).await
            {
                acc.add(resource.clone(), error.to_string());
                return;
            }
            delete_and_verify_volume(provider, target, acc).await;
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
async fn delete_and_verify_volume<P: CleanupProvider>(
    provider: &P,
    target: VolumeTarget<'_, impl VolumeProtection>,
    acc: &mut CleanupAccumulator,
) {
    let VolumeTarget {
        resource,
        ledger,
        protection,
    } = target;
    let Some(guard) = lock_volume_config(protection, resource, acc) else {
        return;
    };
    if !configured_volume_allows_delete(protection, ledger, resource, acc) {
        return;
    }
    let deleted = delete_volume(provider, resource).await;
    drop(guard);
    if !delete_succeeded(deleted, resource, acc) {
        return;
    }
    verify_volume_absent(provider, resource, acc).await;
}

/// Takes the configuration guard, recording a residual on failure.
fn lock_volume_config(
    protection: &impl VolumeProtection,
    resource: &ResourceRef,
    acc: &mut CleanupAccumulator,
) -> Option<VolumeConfigLock> {
    protection
        .lock()
        .map_err(|error| {
            acc.add(
                resource.clone(),
                format!("configuration lock unavailable: {error}"),
            );
        })
        .ok()
}

/// Reports whether configuration permits deleting the volume.
///
/// A configured volume is promoted to retained instead; a failed promotion is
/// reported as residual rather than treated as durable.
fn configured_volume_allows_delete(
    protection: &impl VolumeProtection,
    ledger: &ResourceLedger,
    resource: &ResourceRef,
    acc: &mut CleanupAccumulator,
) -> bool {
    match protection.effective_volume_id() {
        Ok(Some(configured)) if configured.trim() == resource.id().trim() => {
            promote_configured_volume(ledger, resource, acc);
            false
        }
        Ok(_) => true,
        Err(error) => {
            acc.add(
                resource.clone(),
                format!("the configured volume could not be checked: {error}"),
            );
            false
        }
    }
}

/// Promotes a configured volume to retained, recording a failed write.
fn promote_configured_volume(
    ledger: &ResourceLedger,
    resource: &ResourceRef,
    acc: &mut CleanupAccumulator,
) {
    // The operator configured this volume while cleanup ran, so cleanup must
    // detach and preserve it instead of deleting it. If the promotion cannot
    // be persisted, report the volume as residual rather than silently
    // treating a memory-only change as durable.
    if let Err(error) = ledger.promote(resource.kind(), resource.id(), Disposition::Retained) {
        acc.add(
            resource.clone(),
            format!("the retained volume could not be recorded: {error}"),
        );
    }
}

/// Deletes one volume through the API that owns its storage family.
async fn delete_volume<P: CleanupProvider>(
    provider: &P,
    resource: &ResourceRef,
) -> Result<(), ScalewayBackendError> {
    match resource.kind() {
        ResourceKind::BlockVolume => provider.delete_block_volume(resource).await,
        _ => provider.delete_instance_volume(resource).await,
    }
}

/// Reports whether the delete succeeded, recording a failure otherwise.
fn delete_succeeded(
    deleted: Result<(), ScalewayBackendError>,
    resource: &ResourceRef,
    acc: &mut CleanupAccumulator,
) -> bool {
    match deleted {
        Ok(()) | Err(ScalewayBackendError::NotFound { .. }) => true,
        Err(error) => {
            acc.add(resource.clone(), format!("delete failed: {error}"));
            false
        }
    }
}

/// Verifies a deleted volume is absent and records the outcome.
async fn verify_volume_absent<P: CleanupProvider>(
    provider: &P,
    resource: &ResourceRef,
    acc: &mut CleanupAccumulator,
) {
    match volume_state(provider, resource, &acc.project_id).await {
        Ok(VolumeState::Absent) => acc.removed(resource.clone()),
        Ok(_) => acc.add(resource.clone(), "volume is still present after deletion"),
        Err(error) => acc.add(resource.clone(), error.to_string()),
    }
}

/// Returns the cache volume the run would select right now.
///
/// Environment overrides the file, matching the configuration precedence the
/// run uses. The environment is read the way the configuration loader reads
/// it: keys match case-insensitively, and a value that is not valid Unicode is
/// an error rather than an absent override, because falling back to the file
/// could delete the very volume the override names. A file that cannot be read
/// is an error for the same reason: deleting a volume that might be configured
/// is worse than keeping it for a later recovery.
fn selected_volume_id() -> Result<Option<String>, String> {
    if let Some(from_environment) = volume_id_from_environment(&mockable::DefaultEnv)? {
        return Ok(Some(from_environment));
    }
    match ConfigStore::new().current_volume_id() {
        Ok(volume_id) => Ok(volume_id),
        // No TOML candidate at all proves no file configuration exists.
        Err(ConfigStoreError::NoCandidates) => Ok(None),
        Err(error) => Err(error.to_string()),
    }
}

/// Reads the volume override from `env`, matching the loader's case folding.
///
/// `Env::raw` distinguishes an absent variable from one whose value is not
/// valid Unicode; only the absent case is allowed to fall through to the file.
fn volume_id_from_environment(env: &impl mockable::Env) -> Result<Option<String>, String> {
    // Read through the key the environment actually has, not the canonical
    // spelling: a case-sensitive environment addresses `raw` by exact name, so
    // asking for the uppercase form would miss a lowercase override that the
    // configuration loader itself accepts.
    let Some(actual_key) = env
        .all()
        .keys()
        .find(|key| key.eq_ignore_ascii_case(VOLUME_ID_ENV_VAR))
        .cloned()
    else {
        return Ok(None);
    };
    let value = env
        .raw(&actual_key)
        .map_err(|error| format!("{actual_key} is set but could not be read: {error}"))?;
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    Ok(Some(trimmed.to_owned()))
}

#[cfg(test)]
mod tests {
    //! The cleanup-time volume override must match the loader's own reading.

    use std::collections::HashMap;

    use mockable::MockEnv;

    use super::volume_id_from_environment;
    use crate::init_composition::VOLUME_ID_ENV_VAR;

    /// Builds an environment whose case-insensitive map holds `pairs`.
    fn env_with(pairs: &[(&str, &str)]) -> MockEnv {
        let all: HashMap<String, String> = pairs
            .iter()
            .map(|(key, value)| (String::from(*key), String::from(*value)))
            .collect();
        let for_raw = all.clone();
        let mut env = MockEnv::new();
        env.expect_all().returning(move || all.clone());
        env.expect_raw().returning(move |key| {
            for_raw
                .get(key)
                .cloned()
                .ok_or(std::env::VarError::NotPresent)
        });
        env
    }

    #[test]
    fn a_mixed_case_override_is_honoured() {
        let env = env_with(&[("scw_default_volume_id", "vol-cache")]);

        assert_eq!(
            volume_id_from_environment(&env),
            Ok(Some(String::from("vol-cache"))),
            "the loader matches keys case-insensitively, so cleanup must too"
        );
    }

    #[test]
    fn an_absent_override_falls_through_to_the_file() {
        let env = env_with(&[]);

        assert_eq!(volume_id_from_environment(&env), Ok(None));
    }

    #[test]
    fn an_empty_override_falls_through_to_the_file() {
        let env = env_with(&[(VOLUME_ID_ENV_VAR, "   ")]);

        assert_eq!(volume_id_from_environment(&env), Ok(None));
    }

    #[test]
    fn an_undecodable_override_is_an_error_not_a_fallthrough() {
        let mut env = MockEnv::new();
        env.expect_all()
            .returning(|| HashMap::from([(String::from(VOLUME_ID_ENV_VAR), String::new())]));
        env.expect_raw().returning(|_key| {
            Err(std::env::VarError::NotUnicode(std::ffi::OsString::from(
                "x",
            )))
        });

        let error = volume_id_from_environment(&env)
            .expect_err("an unreadable override must not fall through to the file");

        assert!(error.contains(VOLUME_ID_ENV_VAR), "{error}");
    }
}
