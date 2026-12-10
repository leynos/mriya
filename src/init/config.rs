//! Init configuration layering and validation.

use std::ffi::OsString;

use ortho_config::OrthoConfig;
use serde::Deserialize;

use super::error::InitConfigError;
use crate::{
    config_diagnostics::render_without_cli_routes,
    config_store::{ConfigStore, InitField},
    volume::{MIN_VOLUME_SIZE_GB, VolumeTier},
};

/// Environment variable that overrides the volume size.
const SIZE_ENV_VAR: &str = "MRIYA_INIT_VOLUME_SIZE_GB";
/// Environment variable that overrides the storage tier.
const TIER_ENV_VAR: &str = "MRIYA_INIT_VOLUME_TIER";

/// Init-specific configuration values layered via `OrthoConfig`.
#[derive(Clone, Debug, Deserialize, OrthoConfig, PartialEq, Eq)]
#[ortho_config(
    prefix = "MRIYA_INIT",
    discovery(
        app_name = "mriya",
        env_var = "MRIYA_CONFIG_PATH",
        config_file_name = "mriya.toml",
        dotfile_name = ".mriya.toml",
        project_file_name = "mriya.toml"
    )
)]
pub struct InitConfig {
    /// Size of the cache volume in decimal gigabytes (10^9 bytes).
    #[ortho_config(default = 20)]
    pub volume_size_gb: u32,
    /// Block Storage performance tier: `sbs_5k` (default) or `sbs_15k`.
    #[ortho_config(default = "sbs_5k".to_owned())]
    pub volume_tier: String,
}

impl Default for InitConfig {
    fn default() -> Self {
        Self {
            volume_size_gb: 20,
            volume_tier: String::from("sbs_5k"),
        }
    }
}

/// Reports whether `env` supplies `variable` in any casing the loader accepts.
///
/// The derived loader matches environment names case-insensitively (figment's
/// environment provider lower-cases each key), so a spelling such as
/// `mriya_init_volume_size_gb` overrides the file just as the documented
/// upper-case name does. Checking only the exact name would let an overridden
/// file value replace the value the operator set.
fn environment_supplies(env: &impl mockable::Env, variable: &str) -> bool {
    match env.raw(variable) {
        Ok(_) => true,
        // A value the loader cannot decode is not an override it accepts.
        Err(std::env::VarError::NotUnicode(_)) => false,
        Err(std::env::VarError::NotPresent) => env
            .all()
            .keys()
            .any(|key| key.eq_ignore_ascii_case(variable)),
    }
}

impl InitConfig {
    /// Loads init configuration without parsing CLI arguments.
    ///
    /// # Returns
    ///
    /// The merged configuration; call [`InitConfig::validate`] before use.
    ///
    /// # Errors
    ///
    /// Returns [`InitConfigError::Parse`] when merging sources fails.
    pub fn load_without_cli_args() -> Result<Self, InitConfigError> {
        let config = Self::load_from_iter([OsString::from("mriya")])
            .map_err(|err| InitConfigError::Parse(render_without_cli_routes(&err)))?;
        config.with_file_settings(&ConfigStore::new(), &mockable::DefaultEnv)
    }

    /// Applies `[init]` values from the configuration file.
    ///
    /// The derived loader merges the file at its root and does not read the
    /// documented `[init]` table (issue #195).
    ///
    /// # Parameters
    ///
    /// - `store`: configuration store that reads the `[init]` table.
    /// - `env`: environment lookup for the documented `MRIYA_INIT_` overrides.
    ///
    /// # Returns
    ///
    /// The updated configuration. A field whose environment variable is set, in
    /// any casing the loader accepts, keeps the value already held in `self`,
    /// so the documented precedence holds; an overridden file value is not
    /// validated because it has no effect.
    ///
    /// # Errors
    ///
    /// Returns [`InitConfigError::Parse`] when the configuration file cannot be
    /// read or parsed, or when the effective file size cannot be represented
    /// as a decimal gigabyte count.
    pub fn with_file_settings(
        mut self,
        store: &ConfigStore,
        env: &impl mockable::Env,
    ) -> Result<Self, InitConfigError> {
        // The predicate is consulted only for a key the file supplies, so a
        // file with no `[init]` value never needs the environment enumerated
        // for every casing the loader accepts.
        let is_overridden = |field: InitField| match field {
            InitField::VolumeSizeGb => environment_supplies(env, SIZE_ENV_VAR),
            InitField::VolumeTier => environment_supplies(env, TIER_ENV_VAR),
        };
        let Some(settings) = store
            .raw_init_settings(&is_overridden)
            .map_err(|err| InitConfigError::Parse(err.to_string()))?
        else {
            return Ok(self);
        };
        if let Some(size) = settings.volume_size_gb
            && !is_overridden(InitField::VolumeSizeGb)
        {
            // An ineffective file value is never validated: an environment
            // override wins, even when the file holds a value that could not
            // be used as a size.
            let converted = u32::try_from(size).map_err(|_| {
                InitConfigError::Parse(format!(
                    "[init].volume_size_gb value {size} is out of range for a decimal gigabyte count"
                ))
            })?;
            self.volume_size_gb = converted;
        }
        if let Some(tier) = settings.volume_tier
            && !is_overridden(InitField::VolumeTier)
        {
            self.volume_tier = tier;
        }
        Ok(self)
    }

    /// Validates init configuration.
    ///
    /// # Returns
    ///
    /// `Ok(())` when the size meets the provider minimum and the tier is
    /// supported.
    ///
    /// # Errors
    ///
    /// Returns [`InitConfigError::InvalidVolumeSize`] when the configured
    /// volume size is below the provider's 5 GB minimum, and
    /// [`InitConfigError::InvalidVolumeTier`] when the tier is not `sbs_5k` or
    /// `sbs_15k`.
    ///
    /// # Examples
    ///
    /// ```
    /// use mriya::InitConfig;
    ///
    /// let config = InitConfig {
    ///     volume_size_gb: 4,
    ///     volume_tier: String::from("sbs_5k"),
    /// };
    /// assert!(config.validate().is_err());
    ///
    /// let config = InitConfig {
    ///     volume_size_gb: 5,
    ///     volume_tier: String::from("sbs_15k"),
    /// };
    /// assert!(config.validate().is_ok());
    /// ```
    pub fn validate(&self) -> Result<(), InitConfigError> {
        if u64::from(self.volume_size_gb) < MIN_VOLUME_SIZE_GB {
            return Err(InitConfigError::InvalidVolumeSize);
        }
        VolumeTier::parse(&self.volume_tier)?;
        Ok(())
    }

    /// Returns the parsed performance tier.
    ///
    /// # Returns
    ///
    /// The configured tier, ready for a volume request.
    ///
    /// # Errors
    ///
    /// Returns [`InitConfigError::InvalidVolumeTier`] for an unsupported value.
    pub fn tier(&self) -> Result<VolumeTier, InitConfigError> {
        Ok(VolumeTier::parse(&self.volume_tier)?)
    }
}
