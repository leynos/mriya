//! Persistent configuration file updates for Mriya.

use camino::{Utf8Path, Utf8PathBuf};
use cap_std::fs_utf8::Dir;
use ortho_config::{ConfigDiscovery, toml};

mod access;
mod acl;
mod chain;
mod error;
#[cfg(target_os = "freebsd")]
mod freebsd_acl;
mod init;
#[cfg(target_os = "macos")]
mod macos_acl;
mod port;
mod read;
mod write;

pub use error::ConfigStoreError;
pub use init::InitSettings;
pub(crate) use init::{InitField, RawInitSettings};
use read::refuse_symlink_target;

mod selection;
mod volume;

#[cfg(test)]
pub(crate) use volume::{LEGACY_SCALEWAY_SECTION, VOLUME_KEY};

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
pub(crate) const INIT_SECTION: &str = "init";
/// Key within the init table that records the volume size.
pub(crate) const INIT_SIZE_KEY: &str = "volume_size_gb";
/// Key within the init table that records the storage tier.
pub(crate) const INIT_TIER_KEY: &str = "volume_tier";
/// Lock file that serializes the read-check-publish sequence.
///
/// The lock is taken with `flock`, so the name is only used where advisory
/// locks exist.
#[cfg(unix)]
const LOCK_FILE: &str = ".mriya-config.lock";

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
        self.read_init_table(|path, value| init::read_raw_init_settings(path, value, is_overridden))
    }

    /// Reads the discovered `[init]` table with `read`.
    ///
    /// Both readers share this so an absent configuration means the same thing
    /// to each: no candidate file, or no `[init]` table, yields `None`. The
    /// read merges the selected file's `extends` chain and follows a symbolic
    /// link the way the loader does, so inherited and symlinked settings are
    /// applied; only the write path refuses a link, because a rename would
    /// replace it rather than update its referent.
    ///
    /// # Errors
    ///
    /// Returns [`ConfigStoreError`] when selection, reading, or format
    /// validation fails, or when `read` rejects the table.
    fn read_init_table<T>(
        &self,
        read: impl FnOnce(&Utf8Path, &toml::Value) -> Result<Option<T>, ConfigStoreError>,
    ) -> Result<Option<T>, ConfigStoreError> {
        let Some(target) = self.selected_read_target()? else {
            return Ok(None);
        };
        refuse_non_toml(&target.path)?;
        let Some(value) = chain::load_effective_toml(&target.path, &target.native)? else {
            return Ok(None);
        };
        read(&target.path, &value)
    }

    /// Refuses a write target that cannot be edited safely before allocation.
    ///
    /// This runs the same target selection as the write path and rejects a
    /// symbolic link, so `init` does not provision and format a volume for a
    /// file that the final replacement would refuse. The final symlink check
    /// inside [`write::write_config`] remains as the authoritative guard under
    /// the lock.
    ///
    /// # Errors
    ///
    /// Returns the selection, format, non-UTF-8, I/O, or symlink error the
    /// write path would report.
    pub(crate) fn preflight_write_raw(&self) -> Result<(), ConfigStoreError> {
        let target = self.resolve_target()?;
        if !target.exists {
            return Ok(());
        }
        refuse_symlink_target(&target.path)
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
    refuse_non_toml(path)?;
    Ok(ConfigTarget {
        path: path.to_path_buf(),
        exists: true,
    })
}

/// Refuses a selected file whose format the store cannot edit.
fn refuse_non_toml(path: &Utf8Path) -> Result<(), ConfigStoreError> {
    if parses_as_toml(path) {
        return Ok(());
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
    expected_previous: crate::init::ExpectedPrevious<'_>,
) -> Result<(), ConfigStoreError> {
    if expected_previous.is_bound() {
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
