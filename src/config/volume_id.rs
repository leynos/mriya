//! File-backed volume-ID resolution for the configuration loader.

use ortho_config::ScanEnvSource;

use super::{ConfigError, ConfigStore, ConfigStoreError, ScalewayConfig, VOLUME_ID_ENV_VAR};

/// Reports whether the loader's environment layer supplies a volume ID.
///
/// The loader matches its environment keys case-insensitively, so any casing
/// of `SCW_DEFAULT_VOLUME_ID` overrides the file. The scan is non-panicking,
/// so an unrelated non-UTF-8 value cannot abort configuration loading; a
/// present blank value still counts as an environment layer so it is not
/// replaced by the file's value.
fn environment_sets_volume_id(env: &dyn ScanEnvSource) -> bool {
    env.scan().into_iter().any(|(key, _)| {
        key.to_string_lossy()
            .trim()
            .eq_ignore_ascii_case(VOLUME_ID_ENV_VAR)
    })
}

/// Reports whether the merged loader already supplied a usable volume ID.
fn loader_supplied_volume_id(
    config: &ScalewayConfig,
    env: &dyn ScanEnvSource,
    cli_supplied: bool,
) -> bool {
    cli_supplied
        || environment_sets_volume_id(env)
        || config
            .default_volume_id
            .as_deref()
            .is_some_and(|id| !id.trim().is_empty())
}

impl ScalewayConfig {
    /// Applies the volume ID from the documented `[scaleway]` table.
    ///
    /// The derived loader merges the file at its root and does not read TOML
    /// sections (issue #195). A root-level `default_volume_id` is therefore
    /// visible to the loader while a value an earlier release wrote under
    /// `[scaleway]` is not. The store prefers a usable root-level value and
    /// falls back to the legacy section, so an earlier release's ID is still
    /// honoured when the root holds none. An environment or CLI value keeps
    /// the loader's precedence over both.
    ///
    /// A `cli_supplied` value is kept as-is: the derived loader has already
    /// merged an explicit `--default-volume-id` above the environment and file
    /// values, so applying the section here would silently replace the
    /// caller's choice. Passing `true` with a value the loader did not derive
    /// from that flag is therefore not meaningful.
    ///
    /// A YAML or JSON5 file is reported as [`ConfigStoreError::UnsupportedFormat`]
    /// because the store edits TOML only. That is not a load failure: the
    /// derived loader has already read the root-level value from those formats,
    /// so the lookup contributes nothing and the configuration still loads.
    ///
    /// # Parameters
    ///
    /// - `store`: configuration store that reads the root-level and legacy volume IDs.
    /// - `env`: environment scan used to detect `SCW_DEFAULT_VOLUME_ID` in any casing.
    /// - `cli_supplied`: whether the derived loader took the value from an explicit
    ///   `--default-volume-id` flag.
    ///
    /// # Returns
    ///
    /// The updated configuration. An explicit CLI value is kept as-is, and the
    /// legacy section is consulted only when the merged configuration holds no
    /// usable root-level ID. A read-only lookup follows the selected config
    /// file's native path, so a non-UTF-8 path that the loader accepted still
    /// contributes its `[scaleway]` volume ID; writes to that path remain
    /// refused because the store cannot edit it losslessly.
    ///
    /// # Errors
    ///
    /// Returns [`ConfigError::Parse`] when the configuration file cannot be
    /// read or parsed.
    pub fn with_file_volume_id(
        mut self,
        store: &ConfigStore,
        env: &dyn ScanEnvSource,
        cli_supplied: bool,
    ) -> Result<Self, ConfigError> {
        if loader_supplied_volume_id(&self, env, cli_supplied) {
            return Ok(self);
        }
        let file_volume_id = store
            .current_volume_id_raw()
            .or_else(|err| match err {
                ConfigStoreError::UnsupportedFormat { .. } => Ok(None),
                other => Err(other),
            })
            .map_err(|err| ConfigError::Parse(err.to_string()))?;
        if let Some(volume_id) = file_volume_id {
            self.default_volume_id = Some(volume_id);
        }
        Ok(self)
    }
}
