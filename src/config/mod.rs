//! Configuration loading via `ortho-config`.

use std::ffi::OsStr;

use ortho_config::OrthoConfig;
use serde::Deserialize;

use crate::{
    backend::InstanceRequest,
    boot_volume::BootVolumeRequest,
    cloud_init::{CloudInitError, resolve_cloud_init_user_data_with_env},
    config_store::{ConfigStore, ConfigWriter},
};

/// TOML section name for Scaleway configuration.
/// Environment variable that overrides the cache volume ID.
const VOLUME_ID_ENV_VAR: &str = "SCW_DEFAULT_VOLUME_ID";

mod error;
mod validation;

pub use error::ConfigError;

/// Scaleway specific configuration derived from environment variables,
/// configuration files, and CLI flags.
#[derive(Clone, Debug, Deserialize, OrthoConfig, PartialEq, Eq)]
#[ortho_config(
    prefix = "SCW",
    discovery(
        app_name = "mriya",
        env_var = "MRIYA_CONFIG_PATH",
        config_file_name = "mriya.toml",
        dotfile_name = ".mriya.toml",
        project_file_name = "mriya.toml"
    )
)]
pub struct ScalewayConfig {
    /// Access key assigned to the Scaleway application. While not required for
    /// API calls, it is captured to support future audit logging.
    #[serde(default)]
    pub access_key: Option<String>,
    /// Secret key used for authentication. This value is required.
    pub secret_key: String,
    /// Organization identifier used by some Scaleway endpoints.
    #[serde(default)]
    pub default_organization_id: Option<String>,
    /// Project identifier used for billing and resource scoping.
    pub default_project_id: String,
    /// Preferred availability zone. Defaults to `fr-par-1`.
    #[ortho_config(default = "fr-par-1".to_owned())]
    #[serde(default = "default_zone")]
    pub default_zone: String,
    /// Commercial type for new instances. Defaults to `DEV1-S` to minimize
    /// cost during integration tests.
    #[ortho_config(default = "DEV1-S".to_owned())]
    #[serde(default = "default_instance_type")]
    pub default_instance_type: String,
    /// Human-friendly image label (for example `Ubuntu 24.04 Noble Numbat`).
    #[ortho_config(default = "Ubuntu 24.04 Noble Numbat".to_owned())]
    #[serde(default = "default_image")]
    pub default_image: String,
    /// CPU architecture used to select the correct image variant.
    #[ortho_config(default = "x86_64".to_owned())]
    #[serde(default = "default_architecture")]
    pub default_architecture: String,
    /// Optional Block Storage volume ID to attach for persistent caching.
    /// The volume must exist in the same zone as the instance.
    ///
    /// This is the retained cache volume. It never selects the boot disk; use
    /// `boot_volume_type` and `boot_volume_size_gb` for that.
    #[serde(default)]
    pub default_volume_id: Option<String>,
    /// Boot-volume storage type: `l_ssd` (local SSD) or `sbs_volume` (Block
    /// Storage).
    ///
    /// Set it through `SCW_BOOT_VOLUME_TYPE` or the root-level
    /// `boot_volume_type` key in `mriya.toml`. When unset, the backend applies
    /// its documented compatibility default and reports that it did so.
    pub boot_volume_type: Option<String>,
    /// Boot-volume capacity in decimal gigabytes (10^9 bytes).
    ///
    /// Set it through `SCW_BOOT_VOLUME_SIZE_GB` or the root-level
    /// `boot_volume_size_gb` key in `mriya.toml`. When unset, the backend
    /// applies its documented compatibility default and reports that it did
    /// so. Note that this unit differs from the cache volume's
    /// `volume_size_gb`, which is binary gibibytes.
    pub boot_volume_size_gb: Option<u32>,
    /// Optional cloud-init user-data payload (cloud-config YAML or script).
    #[serde(default)]
    pub cloud_init_user_data: Option<String>,
    /// Optional path to a file containing cloud-init user-data.
    #[serde(default)]
    pub cloud_init_user_data_file: Option<String>,
}

/// Long CLI flag generated for `default_volume_id`.
const VOLUME_ID_CLI_FLAG: &str = "--default-volume-id";
/// The same flag with an inline value.
const VOLUME_ID_CLI_FLAG_EQ: &str = "--default-volume-id=";

/// Default availability zone, matching the `ortho_config` default.
fn default_zone() -> String { String::from("fr-par-1") }

/// Default commercial type, matching the `ortho_config` default.
fn default_instance_type() -> String { String::from("DEV1-S") }

/// Default image label, matching the `ortho_config` default.
fn default_image() -> String { String::from("Ubuntu 24.04 Noble Numbat") }

/// Default architecture, matching the `ortho_config` default.
fn default_architecture() -> String { String::from("x86_64") }

/// Reports whether `args` name the volume ID on the command line.
///
/// Only the presence of the flag matters here; the derived loader has already
/// parsed and validated its value. Arguments after a `--` separator belong to
/// the remote command, so they are not options for this process even when they
/// spell the same flag.
///
/// For example, `["mriya", "run", "--default-volume-id", "id"]` and
/// `["mriya", "run", "--default-volume-id=id"]` both report `true`, while
/// `["mriya", "run", "--", "--default-volume-id", "id"]` reports `false`.
fn volume_id_flag_present<I, S>(args: I) -> bool
where
    I: IntoIterator<Item = S>,
    S: AsRef<OsStr>,
{
    args.into_iter()
        .skip(1)
        .take_while(|argument| argument.as_ref() != OsStr::new("--"))
        .any(|argument| {
            let argument = argument.as_ref().to_string_lossy();
            argument == VOLUME_ID_CLI_FLAG || argument.starts_with(VOLUME_ID_CLI_FLAG_EQ)
        })
}

impl ScalewayConfig {
    /// Loads configuration using the `ortho-config` derive. Values merge
    /// defaults, configuration files, environment variables, and CLI flags in
    /// that order of precedence.
    ///
    /// # Errors
    ///
    /// Returns [`ConfigError::Parse`] when the loader fails to merge sources.
    pub fn load_from_sources() -> Result<Self, ConfigError> {
        let config = Self::load().map_err(|err| ConfigError::Parse(err.to_string()))?;
        // The derive gives `--default-volume-id` the highest precedence, so
        // the file section must not overwrite an explicit CLI value.
        config.with_file_volume_id(
            &ConfigStore::new(),
            &mockable::DefaultEnv,
            volume_id_flag_present(std::env::args_os()),
        )
    }

    /// Loads configuration without attempting to parse CLI arguments. Values
    /// still merge defaults, configuration files, and environment variables.
    ///
    /// # Errors
    ///
    /// Returns [`ConfigError::Parse`] when the merge fails.
    pub fn load_without_cli_args() -> Result<Self, ConfigError> {
        let config = Self::load_from_iter([std::ffi::OsString::from("mriya")])
            .map_err(|err| ConfigError::Parse(err.to_string()))?;
        config.with_file_volume_id(&ConfigStore::new(), &mockable::DefaultEnv, false)
    }

    /// Applies the volume ID from the documented `[scaleway]` table.
    ///
    /// The derived loader merges the file at its root and does not read TOML
    /// sections (issue #195). A root-level `default_volume_id` is therefore
    /// visible to the loader while the value written by `mriya init` under
    /// `[scaleway]` is not, and a forced init could report success while the
    /// next run kept the root-level value. The section is the documented
    /// location, so it wins over a root-level value. An environment value
    /// keeps the loader's precedence over both.
    ///
    /// A `cli_supplied` value is kept as-is: the derived loader has already
    /// merged an explicit `--default-volume-id` above the environment and file
    /// values, so applying the section here would silently replace the
    /// caller's choice. Passing `true` with a value the loader did not derive
    /// from that flag is therefore not meaningful.
    ///
    /// # Errors
    ///
    /// Returns [`ConfigError::Parse`] when the configuration file cannot be
    /// read or parsed.
    pub fn with_file_volume_id(
        mut self,
        store: &ConfigStore,
        env: &impl mockable::Env,
        cli_supplied: bool,
    ) -> Result<Self, ConfigError> {
        if cli_supplied || env.raw(VOLUME_ID_ENV_VAR).is_ok() {
            return Ok(self);
        }
        if let Some(volume_id) = store
            .current_volume_id()
            .map_err(|err| ConfigError::Parse(err.to_string()))?
        {
            self.default_volume_id = Some(volume_id);
        }
        Ok(self)
    }

    /// Builds an [`InstanceRequest`] using the configured defaults.
    ///
    /// # Errors
    ///
    /// Returns [`ConfigError`] when validation fails.
    pub fn as_request(&self) -> Result<InstanceRequest, ConfigError> {
        self.as_request_with_env(&mockable::DefaultEnv)
    }

    /// Builds an [`InstanceRequest`], reading `HOME` for `~/` expansion of the
    /// cloud-init file path through `env`.
    ///
    /// Identical to [`Self::as_request`] except for where `HOME` comes from, so
    /// a caller or test can supply its own without changing the process
    /// environment.
    ///
    /// # Errors
    ///
    /// Returns [`ConfigError`] when validation fails.
    pub fn as_request_with_env(
        &self,
        env: &impl mockable::Env,
    ) -> Result<InstanceRequest, ConfigError> {
        self.validate_required_fields()?;
        let cloud_init_user_data = self.resolve_cloud_init_user_data(env)?;
        InstanceRequest::builder()
            .image_label(&self.default_image)
            .instance_type(&self.default_instance_type)
            .zone(&self.default_zone)
            .project_id(&self.default_project_id)
            .organisation_id(self.default_organization_id.clone())
            .architecture(&self.default_architecture)
            .volume_id(self.default_volume_id.clone())
            .boot_volume(self.resolve_boot_volume()?)
            .cloud_init_user_data(cloud_init_user_data)
            .build()
            .map_err(|err| ConfigError::Parse(err.to_string()))
    }

    /// Resolves the boot-volume settings, refusing values the backend cannot
    /// request.
    ///
    /// Each failure names the environment variable that supplies the value,
    /// and the root-level configuration key maps to the same field.
    ///
    /// For example, `boot_volume_type = "l_ssd"` with a size of 20 yields a
    /// fully explicit request, while `"b_ssd"` is refused by name because the
    /// provider no longer accepts it for new volumes.
    ///
    /// # Errors
    ///
    /// Returns [`ConfigError::Parse`] when the type is not one this backend can
    /// request, or when the size is zero. Both messages name the environment
    /// variable a user can change.
    pub fn resolve_boot_volume(&self) -> Result<BootVolumeRequest, ConfigError> {
        let volume_type = self
            .boot_volume_type
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(|value| {
                crate::scaleway::parse_volume_type(value).map_err(|err| {
                    ConfigError::Parse(format!(
                        "{err}; set SCW_BOOT_VOLUME_TYPE to l_ssd or sbs_volume"
                    ))
                })
            })
            .transpose()?;

        let request = BootVolumeRequest {
            volume_type,
            size_gb: self.boot_volume_size_gb,
        };
        request
            .validate()
            .map_err(|error| ConfigError::Parse(format!("{error}: set SCW_BOOT_VOLUME_SIZE_GB")))?;
        Ok(request)
    }

    /// Resolves the inline and file settings into user-data, rewording each
    /// failure in terms of the `SCW_` variables and configuration keys.
    ///
    /// For example, setting only the inline value yields that value, while
    /// setting both the inline value and a file reports
    /// [`ConfigError::CloudInit`] instead of silently preferring one.
    fn resolve_cloud_init_user_data(
        &self,
        env: &impl mockable::Env,
    ) -> Result<Option<String>, ConfigError> {
        resolve_cloud_init_user_data_with_env(
            self.cloud_init_user_data.as_deref(),
            self.cloud_init_user_data_file.as_deref(),
            env,
        )
        .map_err(|err| match err {
            CloudInitError::BothProvided => ConfigError::CloudInit(String::from(concat!(
                "cloud-init user-data can be provided either inline or via a file, not both; ",
                "set only one of SCW_CLOUD_INIT_USER_DATA or SCW_CLOUD_INIT_USER_DATA_FILE ",
                "(or cloud_init_user_data / cloud_init_user_data_file in mriya.toml)"
            ))),
            CloudInitError::InlineEmpty => ConfigError::CloudInit(String::from(concat!(
                "cloud-init user-data must not be empty; set SCW_CLOUD_INIT_USER_DATA ",
                "(or cloud_init_user_data in mriya.toml)"
            ))),
            CloudInitError::FilePathEmpty | CloudInitError::FileEmpty => {
                ConfigError::CloudInit(String::from(concat!(
                    "cloud-init user-data file must not be empty; set SCW_CLOUD_INIT_USER_DATA_FILE ",
                    "(or cloud_init_user_data_file in mriya.toml)"
                )))
            }
            CloudInitError::FileRead { path, message } => ConfigError::CloudInitFileRead {
                path,
                message,
            },
            CloudInitError::HomeUnavailable { path } => ConfigError::CloudInit(format!(
                concat!(
                    "cannot expand `{path}`: HOME is set to a value that is not valid UTF-8; ",
                    "set HOME to a UTF-8 directory or use an absolute cloud-init file path"
                ),
                path = path
            )),
        })
    }

    /// Performs semantic validation on required fields. Error messages include
    /// guidance on how to provide missing values via environment variables or
    /// configuration files.
    ///
    /// # Errors
    ///
    /// Returns [`ConfigError::MissingField`] when a required field is empty.
    pub fn validate(&self) -> Result<(), ConfigError> {
        self.validate_required_fields()?;
        Ok(())
    }

    /// Checks the secret key, project ID, image, instance type, zone, and
    /// architecture are non-blank, reporting the first that is not.
    ///
    /// The optional settings are not checked here.
    ///
    /// For example, a configuration with a blank secret key and a valid
    /// project ID reports only the secret key, because the first failure
    /// returns immediately rather than collecting every problem.
    fn validate_required_fields(&self) -> Result<(), ConfigError> {
        validation::require_field(
            &self.secret_key,
            &validation::FieldMetadata::new(
                "Scaleway API secret key",
                "SCW_SECRET_KEY",
                "secret_key",
            ),
        )?;
        validation::require_field(
            &self.default_project_id,
            &validation::FieldMetadata::new(
                "Scaleway project ID",
                "SCW_DEFAULT_PROJECT_ID",
                "default_project_id",
            ),
        )?;
        validation::require_field(
            &self.default_image,
            &validation::FieldMetadata::new("VM image", "SCW_DEFAULT_IMAGE", "default_image"),
        )?;
        validation::require_field(
            &self.default_instance_type,
            &validation::FieldMetadata::new(
                "instance type",
                "SCW_DEFAULT_INSTANCE_TYPE",
                "default_instance_type",
            ),
        )?;
        validation::require_field(
            &self.default_zone,
            &validation::FieldMetadata::new(
                "availability zone",
                "SCW_DEFAULT_ZONE",
                "default_zone",
            ),
        )?;
        validation::require_field(
            &self.default_architecture,
            &validation::FieldMetadata::new(
                "CPU architecture",
                "SCW_DEFAULT_ARCHITECTURE",
                "default_architecture",
            ),
        )?;
        Ok(())
    }
}

#[cfg(test)]
mod tests;
