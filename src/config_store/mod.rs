//! Persistent configuration file updates for Mriya.

use camino::{Utf8Path, Utf8PathBuf};
use cap_std::{ambient_authority, fs_utf8::Dir};
use ortho_config::ConfigDiscovery;

mod access;
mod error;
mod init;
mod read;
mod write;

pub use error::ConfigStoreError;
pub use init::InitSettings;
pub(crate) use init::{InitField, RawInitSettings};
use read::{
    parse_toml,
    path_exists,
    read_config,
    read_config_following_links,
    read_config_if_present,
    split_config_path,
};
use write::write_config;

mod selection;
mod volume;

#[cfg(test)]
pub(crate) use volume::{LEGACY_SCALEWAY_SECTION, VOLUME_KEY};
use volume::{read_volume_id, write_volume_id_value};

/// Application name that seeds `OrthoConfig` discovery paths.
const APP_NAME: &str = "mriya";

/// Environment variable that overrides the configuration file location.
const CONFIG_ENV_VAR: &str = "MRIYA_CONFIG_PATH";

/// File name searched for in the user and system configuration directories.
const CONFIG_FILE_NAME: &str = "mriya.toml";

/// Hidden file name searched for in the home directory.
const DOTFILE_NAME: &str = ".mriya.toml";

/// File name searched for in the project (working) directory.
const PROJECT_FILE_NAME: &str = "mriya.toml";
/// TOML table that holds the initialization settings.
const INIT_SECTION: &str = "init";
/// Key within the init table that records the volume size.
const INIT_SIZE_KEY: &str = "volume_size_gb";
/// Key within the init table that records the storage tier.
const INIT_TIER_KEY: &str = "volume_tier";
/// Lock file that serializes the read-check-publish sequence.
///
/// The lock is taken with `flock`, so the name is only used where advisory
/// locks exist.
#[cfg(unix)]
const LOCK_FILE: &str = ".mriya-config.lock";

/// Abstraction over configuration writers for dependency injection.
pub trait ConfigWriter {
    /// Returns the currently configured volume ID, if present.
    ///
    /// This is a read-only lookup, so it follows a symbolic link the way the
    /// loader does; the write path still refuses one.
    ///
    /// # Errors
    ///
    /// Returns [`ConfigStoreError`] when the configuration file cannot be
    /// accessed or parsed.
    fn current_volume_id(&self) -> Result<Option<String>, ConfigStoreError>;

    /// Writes the volume ID to the configuration file.
    ///
    /// # Parameters
    ///
    /// - `volume_id`: identifier to record; surrounding whitespace is trimmed.
    /// - `force`: replaces a value already configured instead of refusing.
    /// - `expected_previous`: binds the write to the value the caller checked: `None` leaves it
    ///   unbound, `Some(None)` requires that no volume ID is configured (an existing file without
    ///   one is updated), and `Some(Some(id))` requires that ID. The comparison happens under the
    ///   lock, so a concurrent edit cannot slip an unchecked volume past the writer. This platform
    ///   refuses a bound write when it cannot provide that lock.
    ///
    /// # Returns
    ///
    /// The configuration file that was updated.
    ///
    /// # Errors
    ///
    /// Returns [`ConfigStoreError`] when reading or updating configuration
    /// content fails, or when the file no longer holds `expected_previous`.
    fn write_volume_id(
        &self,
        volume_id: &str,
        force: bool,
        expected_previous: Option<Option<&str>>,
    ) -> Result<Utf8PathBuf, ConfigStoreError>;
}

/// Updates `mriya.toml` using `OrthoConfig`'s discovery search order.
#[derive(Clone, Debug)]
pub struct ConfigStore {
    /// Supplies the ordered candidate paths for the configuration file.
    discovery: ConfigDiscovery,
}

impl ConfigStore {
    /// Builds a config store using the standard Mriya discovery settings.
    #[must_use]
    pub fn new() -> Self {
        Self {
            discovery: ConfigDiscovery::builder(APP_NAME)
                .env_var(CONFIG_ENV_VAR)
                .config_file_name(CONFIG_FILE_NAME)
                .dotfile_name(DOTFILE_NAME)
                .project_file_name(PROJECT_FILE_NAME)
                .build(),
        }
    }

    /// Builds a config store using an explicit discovery configuration.
    #[must_use]
    pub const fn with_discovery(discovery: ConfigDiscovery) -> Self { Self { discovery } }

    /// Reads the documented `[init]` settings from the discovered file.
    ///
    /// For example, a file holding
    /// `[init]\nvolume_size_gb = 42\nvolume_tier = "sbs_15k"` yields both
    /// values.
    ///
    /// # Returns
    ///
    /// The documented `[init]` settings, or `None` when no candidate file
    /// exists or the file has no `[init]` table.
    ///
    /// # Errors
    ///
    /// Returns [`ConfigStoreError`] when the file cannot be read or parsed, or
    /// when a key has the wrong type or an out-of-range size.
    pub fn init_settings(&self) -> Result<Option<InitSettings>, ConfigStoreError> {
        self.read_init_table(init::read_init_settings)
    }

    /// Reads the raw `[init]` values without range-checking the size.
    ///
    /// The init overlay uses this so an environment override can replace the
    /// file size before it is validated; only the effective value is checked.
    /// A key the file supplies and `is_overridden` reports as replaced is
    /// decoded leniently, so a file value the environment supersedes cannot
    /// fail the read with a type error.
    ///
    /// # Returns
    ///
    /// The raw `[init]` values, or `None` when no candidate file exists or the
    /// file has no `[init]` table.
    ///
    /// # Errors
    ///
    /// Returns [`ConfigStoreError`] when the file cannot be read or parsed, or
    /// when an effective key has the wrong type.
    pub(crate) fn raw_init_settings(
        &self,
        is_overridden: &dyn Fn(InitField) -> bool,
    ) -> Result<Option<RawInitSettings>, ConfigStoreError> {
        self.read_init_table(|path, contents| {
            init::read_raw_init_settings(path, contents, is_overridden)
        })
    }

    /// Reads the discovered `[init]` table with `read`.
    ///
    /// Both readers share this so an absent configuration means the same thing
    /// to each: no candidate file, or no `[init]` table, yields `None`.
    ///
    /// # Errors
    ///
    /// Returns [`ConfigStoreError`] when selection or reading fails, or when
    /// `read` rejects the table.
    fn read_init_table<T>(
        &self,
        read: impl FnOnce(&Utf8Path, &str) -> Result<Option<T>, ConfigStoreError>,
    ) -> Result<Option<T>, ConfigStoreError> {
        let target = self.resolve_target()?;
        if !target.exists {
            return Ok(None);
        }
        let contents = read_config(&target.path)?;
        read(&target.path, &contents)
    }

    /// Picks the file discovery loaded, or the last TOML candidate (marked as
    /// not existing) when no file loaded.
    ///
    /// The selected path comes from the same discovery outcome that validates
    /// the required selector, so a file disappearing between validation and
    /// selection cannot redirect the write to another candidate. A selected
    /// path that is not valid UTF-8 is refused because this store edits
    /// through UTF-8 paths.
    ///
    /// # Errors
    ///
    /// Returns `Selection` when a required selector cannot be loaded,
    /// `NonUtf8Path` when the selected path is not valid UTF-8, `NoCandidates`
    /// when discovery yields no TOML candidate, `Io` when an existence check
    /// fails, or `UnsupportedFormat` when the selected file is not TOML.
    fn resolve_target(&self) -> Result<ConfigTarget, ConfigStoreError> {
        if let Some(selected) = self.selected_path()? {
            return existing_target(&selected);
        }

        let candidates = self.discovery.utf8_candidates();
        let Some(fallback) = candidates
            .iter()
            .rev()
            .find(|path| parses_as_toml(path))
            .cloned()
        else {
            return Err(ConfigStoreError::NoCandidates);
        };
        Ok(ConfigTarget {
            path: fallback,
            exists: false,
        })
    }
}

/// The target for a discovered file that exists, refusing a non-TOML format.
fn existing_target(path: &Utf8Path) -> Result<ConfigTarget, ConfigStoreError> {
    if parses_as_toml(path) {
        return Ok(ConfigTarget {
            path: path.to_path_buf(),
            exists: true,
        });
    }
    Err(ConfigStoreError::UnsupportedFormat {
        path: path.to_path_buf(),
        format: path.extension().unwrap_or("unknown").to_owned(),
    })
}

/// Whether the loader parses `path` as TOML.
///
/// `ortho_config` selects YAML for `yaml`/`yml` and JSON5 for `json`/`json5`;
/// every other extension, including none, is parsed as TOML. The store mirrors
/// that classification so it refuses exactly the files it cannot edit.
fn parses_as_toml(path: &Utf8Path) -> bool {
    const NON_TOML: [&str; 4] = ["json", "json5", "yaml", "yml"];
    let Some(extension) = path.extension() else {
        return true;
    };
    !NON_TOML
        .iter()
        .any(|candidate| extension.eq_ignore_ascii_case(candidate))
}

impl Default for ConfigStore {
    fn default() -> Self { Self::new() }
}

impl ConfigWriter for ConfigStore {
    fn current_volume_id(&self) -> Result<Option<String>, ConfigStoreError> {
        let target = self.resolve_target()?;
        if !target.exists {
            return Ok(None);
        }

        // The loader follows a symlinked selection, so this read-only lookup
        // must follow it too rather than refuse a configuration that loads.
        let contents = read_config_following_links(&target.path)?;
        let value = parse_toml(&target.path, &contents)?;
        read_volume_id(&target.path, &value)
    }

    fn write_volume_id(
        &self,
        volume_id: &str,
        force: bool,
        expected_previous: Option<Option<&str>>,
    ) -> Result<Utf8PathBuf, ConfigStoreError> {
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
        let contents = read_config_if_present(&target.path)?.unwrap_or_default();

        let mut value = parse_toml(&target.path, &contents)?;
        let existing = read_volume_id(&target.path, &value)?;
        if let Some(expected) = expected_previous
            && existing.as_deref() != expected
        {
            return Err(ConfigStoreError::VolumeChangedSinceCheck {
                path: target.path.clone(),
                expected: expected.map(str::to_owned),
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

/// The configuration file chosen for a read or write.
#[derive(Clone, Debug)]
struct ConfigTarget {
    /// Location of the file, whether or not it exists yet.
    path: Utf8PathBuf,
    /// Whether the file was found on disk; a missing file is treated as empty
    /// and created on write.
    exists: bool,
}

/// Takes the exclusive configuration lock for this update.
///
/// The lock is held from the read that checks for an existing ID through the
/// rename that publishes the new one, so two unforced runs cannot both pass
/// the check. The lock is released when the returned file is dropped.
#[cfg(unix)]
fn lock_config(dir: &Dir, path: &Utf8Path) -> Result<cap_std::fs_utf8::File, ConfigStoreError> {
    let mut options = cap_std::fs_utf8::OpenOptions::new();
    options.read(true).write(true).create(true);
    let file = dir
        .open_with(LOCK_FILE, &options)
        .map_err(|err| ConfigStoreError::Io {
            path: path.to_path_buf(),
            message: err.to_string(),
        })?;
    rustix::fs::flock(&file, rustix::fs::FlockOperation::LockExclusive).map_err(|err| {
        ConfigStoreError::Io {
            path: path.to_path_buf(),
            message: err.to_string(),
        }
    })?;
    Ok(file)
}

/// Leaves unbound updates unserialized where advisory locks are unavailable.
///
/// A bound replacement cannot be made safe without the lock, so
/// [`refuse_unserialized_replacement`] rejects it at the call site.
#[cfg(not(unix))]
fn lock_config(_dir: &Dir, _path: &Utf8Path) -> Result<(), ConfigStoreError> { Ok(()) }

/// Refuses a checked replacement where no advisory lock can serialize it.
///
/// The check and the publication must happen under one lock. Without it, two
/// concurrent forced runs could both observe the same previous value and both
/// publish, so the bound write is rejected instead of racing.
#[cfg(not(unix))]
fn refuse_unserialized_replacement(
    path: &Utf8Path,
    expected_previous: Option<Option<&str>>,
) -> Result<(), ConfigStoreError> {
    if expected_previous.is_some() {
        return Err(ConfigStoreError::ForcedReplacementUnsupported {
            path: path.to_path_buf(),
        });
    }
    Ok(())
}

#[cfg(test)]
mod selection_tests;
#[cfg(test)]
mod test_support;
#[cfg(test)]
mod tests;
