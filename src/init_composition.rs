//! Composition of an init request with the environment boundary.
//!
//! The `init` request and guard must not scan the process environment or read
//! configuration files. This module is the adapter: it scans the injected
//! environment source, translates the result into the domain's
//! [`VolumeIdSource`], resolves the `[init]` configuration overlay, and builds
//! the request the binary runs with.

use std::{borrow::Cow, ffi::OsString};

use camino::Utf8PathBuf;
use ortho_config::{MergeLayer, MergeProvenance, ScanEnvSource, declarative::LayerComposition};

use crate::{
    config_diagnostics::render_without_cli_routes,
    config_store::{ConfigStore, INIT_SECTION, INIT_SIZE_KEY, INIT_TIER_KEY, InitField},
    init::{
        InitConfig,
        InitConfigError,
        InitRequest,
        InitRequestError,
        InitRequestInputs,
        VolumeIdSource,
    },
};

/// Environment variable that overrides the volume size.
const SIZE_ENV_VAR: &str = "MRIYA_INIT_VOLUME_SIZE_GB";
/// Environment variable that overrides the storage tier.
const TIER_ENV_VAR: &str = "MRIYA_INIT_VOLUME_TIER";

/// Errors raised while composing a request from configuration and environment.
#[derive(Debug, thiserror::Error)]
pub enum InitCompositionError {
    /// Raised when the request itself is invalid.
    #[error(transparent)]
    Request(#[from] InitRequestError),
    /// Raised when the volume-ID variable cannot be decoded as UTF-8.
    #[error("{variable} is not valid UTF-8; unset it or give it a UTF-8 volume ID")]
    NonUtf8VolumeId {
        /// Name of the environment variable.
        variable: &'static str,
    },
}

/// Environment variable that supplies the volume ID directly.
pub const VOLUME_ID_ENV_VAR: &str = "SCW_DEFAULT_VOLUME_ID";

/// Reads the volume-ID variable through an injected environment boundary.
///
/// The key match is case-insensitive, because the loader's environment
/// provider matches keys that way; a guard that looked only for the canonical
/// spelling would miss a value the loader still applies.
///
/// # Parameters
///
/// - `env`: the scan source to read. It must describe the same environment that resolved the
///   configuration being checked; the loader's `process_scan_env_source` and a test `MapEnv` are
///   the expected sources.
///
/// # Returns
///
/// [`VolumeIdSource::None`] when no spelling of the variable is present,
/// [`VolumeIdSource::Environment`] with the trimmed value when it is usable,
/// and `Environment(String::new())` for a present blank value so the
/// orchestrator refuses it.
///
/// # Errors
///
/// Returns [`InitCompositionError::NonUtf8VolumeId`] for a value the boundary
/// cannot decode.
pub fn environment_volume_id(
    env: &dyn ortho_config::ScanEnvSource,
) -> Result<VolumeIdSource, InitCompositionError> {
    let mut found = VolumeIdSource::None;
    for (key, raw) in env.scan() {
        if !key
            .to_string_lossy()
            .eq_ignore_ascii_case(VOLUME_ID_ENV_VAR)
        {
            continue;
        }
        let text = raw
            .into_string()
            .map_err(|_| InitCompositionError::NonUtf8VolumeId {
                variable: VOLUME_ID_ENV_VAR,
            })?;
        // A blank layer is still a layer: record it as an environment value so
        // the orchestrator refuses before any backend work.
        found = VolumeIdSource::Environment {
            variable: VOLUME_ID_ENV_VAR,
            value: text.trim().to_owned(),
        };
    }
    Ok(found)
}

/// Builds the init request the binary would use for a loaded configuration.
///
/// This is the composition root's whole decision: the request is built from
/// configuration, and the environment's own volume ID is translated into the
/// domain source so the orchestrator can refuse it.
///
/// # Parameters
///
/// - `inputs`: the loaded configuration and the overwrite flag. `scaleway` must have been loaded
///   from the same environment `env` describes.
/// - `env`: the scan source that detects the volume-ID variable, typically
///   `ortho_config::process_scan_env_source` in production and a `MapEnv` in tests.
///
/// # Returns
///
/// A request whose [`VolumeIdSource`] is `Environment` when the variable is
/// present (including blank) and otherwise the `File` or `None` source that
/// `InitRequest::from_config_with_source` derives from the resolved ID and the
/// absent scan.
///
/// # Errors
///
/// Returns the configuration or environment errors described by
/// [`InitRequestError`].
pub fn request_from_loaded_config(
    inputs: InitRequestInputs<'_>,
    env: &dyn ortho_config::ScanEnvSource,
) -> Result<InitRequest, InitCompositionError> {
    let source = environment_volume_id(env)?;
    // The source is passed in once. An absent variable is `None`, which the
    // constructor turns into `File` when the resolved configuration carries an
    // ID, including one inherited through `extends`; it is never applied after
    // construction.
    let request = InitRequest::from_config_with_source(inputs, source)?;
    Ok(request)
}

/// Reports whether `env` supplies `variable` in any casing the loader accepts.
///
/// The derived loader matches environment names case-insensitively (figment's
/// environment provider lower-cases each key), so a spelling such as
/// `mriya_init_volume_size_gb` overrides the file just as the documented
/// upper-case name does. Checking only the exact name would let an overridden
/// file value replace the value the operator set. The scan is non-panicking,
/// so an unrelated variable with a non-UTF-8 value cannot abort init.
fn environment_supplies(env: &dyn ScanEnvSource, variable: &str) -> bool {
    env.scan()
        .into_iter()
        .any(|(key, _)| key.to_string_lossy().trim().eq_ignore_ascii_case(variable))
}

/// Reports whether a file layer carries the key inside its `[init]` table.
fn layer_section_has(value: &serde_json::Value, key: &str) -> bool {
    value
        .get(INIT_SECTION)
        .and_then(serde_json::Value::as_object)
        .is_some_and(|section| section.contains_key(key))
}

/// Removes a root-level key that a higher-precedence source makes ineffective.
///
/// The typed loader decodes the root value before the `[init]` overlay runs, so
/// an invalid root value would fail even when `[init]` or the environment
/// supplies the effective value. Removing only an ineffective key lets the
/// effective source decode normally; an effective invalid root value stays in
/// place and is still rejected.
fn remove_overridden_root_key(
    layers: Vec<MergeLayer<'static>>,
    is_overridden: bool,
    key: &str,
) -> Vec<MergeLayer<'static>> {
    if !is_overridden {
        return layers;
    }
    layers
        .into_iter()
        .map(|layer| {
            if layer.provenance() != MergeProvenance::File {
                return layer;
            }
            let path = layer.path().map(Utf8PathBuf::from);
            let mut value = layer.into_value();
            if let Some(object) = value.as_object_mut() {
                object.remove(key);
            }
            MergeLayer::file(Cow::Owned(value), path)
        })
        .collect()
}

/// Loads init configuration without parsing CLI arguments.
///
/// The configuration file and environment are reached only through this
/// composition adapter; [`InitConfig`] itself carries no I/O. The documented
/// `[init]` precedence is resolved before the typed merge, so an invalid
/// root-level value cannot block an effective `[init]` or environment value.
///
/// # Returns
///
/// The merged configuration; call [`InitConfig::validate`] before use.
///
/// # Errors
///
/// Returns [`InitConfigError::Parse`] when merging sources fails.
pub fn load_init_config_without_cli_args() -> Result<InitConfig, InitConfigError> {
    let env = ortho_config::process_scan_env_source();
    let composition = InitConfig::compose_layers_from_iter_with_sources(
        [OsString::from("mriya")],
        ortho_config::process_env_source(),
        env.clone(),
    );
    let (layers, errors) = composition.into_parts();
    let size_section = layers.iter().any(|layer| {
        layer.provenance() == MergeProvenance::File
            && layer_section_has(layer.value(), INIT_SIZE_KEY)
    });
    let tier_section = layers.iter().any(|layer| {
        layer.provenance() == MergeProvenance::File
            && layer_section_has(layer.value(), INIT_TIER_KEY)
    });
    let size_overridden = environment_supplies(env.as_ref(), SIZE_ENV_VAR) || size_section;
    let tier_overridden = environment_supplies(env.as_ref(), TIER_ENV_VAR) || tier_section;
    let size_pruned = remove_overridden_root_key(layers, size_overridden, INIT_SIZE_KEY);
    let pruned_layers = remove_overridden_root_key(size_pruned, tier_overridden, INIT_TIER_KEY);
    let config = LayerComposition::new(pruned_layers, errors)
        .into_merge_result(InitConfig::merge_from_layers)
        .map_err(|err| InitConfigError::Parse(render_without_cli_routes(&err)))?;
    init_config_with_file_settings(config, &ConfigStore::new(), env.as_ref())
}

/// Applies `[init]` values from the configuration file.
///
/// The derived loader merges the file at its root and does not read the
/// documented `[init]` table (issue #195).
///
/// # Parameters
///
/// - `config`: configuration already resolved from the loader's root-level, environment and default
///   layers.
/// - `store`: configuration store that reads the `[init]` table.
/// - `env`: scanning environment source for the documented `MRIYA_INIT_` overrides. Production
///   passes `ortho_config::process_scan_env_source`; tests can pass a `MapEnv`.
///
/// # Returns
///
/// The updated configuration. A field whose environment variable is set, in
/// any casing the loader accepts, keeps the value already held in `config`, so
/// the documented precedence holds; an overridden file value is not validated
/// because it has no effect.
///
/// # Errors
///
/// Returns [`InitConfigError::Parse`] when the configuration file cannot be
/// read or parsed, or when the effective file size cannot be represented as a
/// decimal gigabyte count.
pub fn init_config_with_file_settings(
    mut config: InitConfig,
    store: &ConfigStore,
    env: &dyn ScanEnvSource,
) -> Result<InitConfig, InitConfigError> {
    // The predicate is consulted only for a key the file supplies, so a file
    // with no `[init]` value never needs the environment enumerated for every
    // casing the loader accepts.
    let is_overridden = |field: InitField| match field {
        InitField::VolumeSizeGb => environment_supplies(env, SIZE_ENV_VAR),
        InitField::VolumeTier => environment_supplies(env, TIER_ENV_VAR),
    };
    let Some(settings) = store
        .raw_init_settings(&is_overridden)
        .map_err(|err| InitConfigError::Parse(err.to_string()))?
    else {
        return Ok(config);
    };
    if let Some(size) = settings.volume_size_gb
        && !is_overridden(InitField::VolumeSizeGb)
    {
        // An ineffective file value is never validated: an environment
        // override wins, even when the file holds a value that could not be
        // used as a size.
        let converted = u32::try_from(size).map_err(|_| {
            InitConfigError::Parse(format!(
                "[init].volume_size_gb value {size} is out of range for a decimal gigabyte count"
            ))
        })?;
        config.volume_size_gb = converted;
    }
    if let Some(tier) = settings.volume_tier
        && !is_overridden(InitField::VolumeTier)
    {
        config.volume_tier = tier;
    }
    Ok(config)
}

#[cfg(test)]
#[path = "init_composition_tests.rs"]
mod tests;
