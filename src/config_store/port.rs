//! Adapter between the configuration store and the init configuration port.
//!
//! The store's filesystem errors stay inside this adapter. The init workflow
//! receives domain outcomes and errors: a written file whose durability could
//! not be confirmed is an outcome, not an error, so the domain decides not to
//! roll the volume back.

use camino::Utf8PathBuf;
use cap_std::{ambient_authority, fs_utf8::Dir};

#[cfg(not(unix))]
use super::refuse_unserialized_replacement;
use super::{
    ConfigStore,
    ConfigStoreError,
    chain::load_effective_toml,
    lock_config,
    read::{parse_toml, read_config_if_present, split_config_path},
    refuse_non_toml,
    volume::{read_volume_id, write_volume_id_value},
    write::write_config,
};
use crate::init::{ConfigWriter, ExpectedPrevious, VolumeConfigError, VolumeConfigOutcome};

impl ConfigStore {
    /// Reads the configured volume ID, returning the store error unchanged.
    ///
    /// The read follows the selected file's `extends` chain and any symbolic
    /// link, matching the loader. A selected non-UTF-8 path is read through its
    /// native candidate; a legacy `[scaleway]` ID in that file is still
    /// reported under [`ConfigStoreError::UnsupportedFormat`] only when the
    /// format is not TOML, never as `Ok(None)`.
    pub(crate) fn current_volume_id_raw(&self) -> Result<Option<String>, ConfigStoreError> {
        let Some(target) = self.selected_read_target()? else {
            return Ok(None);
        };
        refuse_non_toml(&target.path)?;
        let Some(value) = load_effective_toml(&target.path, &target.native)? else {
            return Ok(None);
        };
        read_volume_id(&target.path, &value)
    }

    /// Publishes a volume ID, returning store errors and unconfirmed writes
    /// unchanged for the adapter to translate.
    pub(crate) fn write_volume_id_raw(
        &self,
        volume_id: &str,
        force: bool,
        expected_previous: ExpectedPrevious<'_>,
    ) -> Result<Utf8PathBuf, ConfigStoreError> {
        self.preflight_write_raw()?;
        let target = self.resolve_target()?;
        // Without an advisory lock the expected-value comparison and the
        // publication are not atomic, so a bound replacement is refused before
        // anything is read or created.
        #[cfg(not(unix))]
        refuse_unserialized_replacement(&target.path, expected_previous)?;
        let (parent, _) = split_config_path(&target.path)?;
        Dir::create_ambient_dir_all(parent, ambient_authority()).map_err(|err| {
            ConfigStoreError::Io {
                path: parent.to_path_buf(),
                message: err.to_string(),
            }
        })?;
        let dir = Dir::open_ambient_dir(parent, ambient_authority()).map_err(|err| {
            ConfigStoreError::Io {
                path: parent.to_path_buf(),
                message: err.to_string(),
            }
        })?;
        #[cfg(unix)]
        let _lock = lock_config(&dir, &target.path)?;
        #[cfg(not(unix))]
        lock_config(&dir, &target.path)?;
        // Another writer may have published the file since discovery, so the
        // decision is made from the state read under the lock. Only a typed
        // `NotFound` is treated as an empty document.
        let local = read_config_if_present(&target.path)?;

        let mut value = parse_toml(&target.path, local.as_deref().unwrap_or_default())?;
        // The check must compare the effective value, including IDs inherited
        // through `extends`, because a parent change to a legacy volume after
        // the caller's check is exactly what the bound write must see.
        let existing = if local.is_some() {
            load_effective_toml(&target.path, target.path.as_std_path())?
                .map(|effective| read_volume_id(&target.path, &effective))
                .transpose()?
                .flatten()
        } else {
            None
        };
        if !expected_previous.is_satisfied_by(existing.as_deref()) {
            return Err(ConfigStoreError::VolumeChangedSinceCheck {
                path: target.path.clone(),
                expected: expected_previous.expected_id(),
                actual: existing,
            });
        }
        if let Some(configured) = existing
            && !force
        {
            return Err(ConfigStoreError::VolumeAlreadyConfigured {
                volume_id: configured,
            });
        }

        write_volume_id_value(&target.path, &mut value, volume_id)?;
        write_config(&target.path, &value)?;
        Ok(target.path)
    }
}

impl ConfigWriter for ConfigStore {
    fn current_volume_id(&self) -> Result<Option<String>, VolumeConfigError> {
        self.current_volume_id_raw().map_err(translate_store_error)
    }

    fn preflight_write(&self) -> Result<(), VolumeConfigError> {
        self.preflight_write_raw().map_err(translate_store_error)
    }

    fn write_volume_id(
        &self,
        volume_id: &str,
        force: bool,
        expected_previous: ExpectedPrevious<'_>,
    ) -> Result<VolumeConfigOutcome, VolumeConfigError> {
        translate_write_result(self.write_volume_id_raw(volume_id, force, expected_previous))
    }
}

/// Translates a store write result into the init port's outcome.
fn translate_write_result(
    result: Result<Utf8PathBuf, ConfigStoreError>,
) -> Result<VolumeConfigOutcome, VolumeConfigError> {
    match result {
        Ok(path) => Ok(VolumeConfigOutcome::Published(path)),
        Err(ConfigStoreError::NotDurable { path }) => Ok(VolumeConfigOutcome::Unconfirmed(path)),
        Err(error) => Err(translate_store_error(error)),
    }
}

/// Translates a store error into the init port's domain error.
fn translate_store_error(error: ConfigStoreError) -> VolumeConfigError {
    match error {
        ConfigStoreError::NoCandidates => VolumeConfigError::NoCandidates,
        ConfigStoreError::Io { path, message } => VolumeConfigError::Access { path, message },
        ConfigStoreError::Parse { path, message } => VolumeConfigError::Parse { path, message },
        ConfigStoreError::InvalidStructure { path, message } => {
            VolumeConfigError::InvalidStructure { path, message }
        }
        ConfigStoreError::VolumeAlreadyConfigured { volume_id } => {
            VolumeConfigError::AlreadyConfigured { volume_id }
        }
        ConfigStoreError::VolumeChangedSinceCheck {
            path,
            expected,
            actual,
        } => VolumeConfigError::ChangedSinceCheck {
            path,
            expected,
            actual,
        },
        ConfigStoreError::UnsupportedFormat { path, format } => {
            VolumeConfigError::UnsupportedFormat { path, format }
        }
        ConfigStoreError::Selection { message } => VolumeConfigError::Selection { message },
        ConfigStoreError::NonUtf8Path => VolumeConfigError::NonUtf8Path,
        ConfigStoreError::ForcedReplacementUnsupported { path } => {
            VolumeConfigError::ForcedReplacementUnsupported { path }
        }
        ConfigStoreError::OwnershipChanged { path } => VolumeConfigError::OwnershipChanged { path },
        ConfigStoreError::GroupChanged { path } => VolumeConfigError::GroupChanged { path },
        ConfigStoreError::AccessControlUnsupported { path } => {
            VolumeConfigError::AccessControlUnsupported { path }
        }
        ConfigStoreError::Symlinked { path } => VolumeConfigError::Symlinked { path },
        ConfigStoreError::NotDurable { path } => VolumeConfigError::Access {
            path,
            message: String::from("the written configuration could not be flushed to disk"),
        },
    }
}

#[cfg(test)]
mod tests {
    //! Unit tests for the store-to-port translation.

    use super::*;

    #[test]
    fn a_written_but_unflushed_file_is_an_unconfirmed_outcome() {
        let path = Utf8PathBuf::from("mriya.toml");
        let outcome =
            translate_write_result(Err(ConfigStoreError::NotDurable { path: path.clone() }))
                .expect("an unconfirmed write is an outcome, not an error");

        assert_eq!(outcome, VolumeConfigOutcome::Unconfirmed(path));
        assert_eq!(outcome.path(), &Utf8PathBuf::from("mriya.toml"));
    }

    #[test]
    fn filesystem_refusals_keep_their_domain_variant() {
        let path = Utf8PathBuf::from("mriya.toml");
        for (store, domain) in [
            (
                ConfigStoreError::Symlinked { path: path.clone() },
                VolumeConfigError::Symlinked { path: path.clone() },
            ),
            (
                ConfigStoreError::OwnershipChanged { path: path.clone() },
                VolumeConfigError::OwnershipChanged { path: path.clone() },
            ),
            (
                ConfigStoreError::GroupChanged { path: path.clone() },
                VolumeConfigError::GroupChanged { path: path.clone() },
            ),
            (
                ConfigStoreError::AccessControlUnsupported { path: path.clone() },
                VolumeConfigError::AccessControlUnsupported { path: path.clone() },
            ),
            (
                ConfigStoreError::NonUtf8Path,
                VolumeConfigError::NonUtf8Path,
            ),
        ] {
            assert_eq!(translate_store_error(store), domain);
        }
    }
}
