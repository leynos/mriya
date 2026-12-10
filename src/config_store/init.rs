//! Reading the documented `[init]` settings from the configuration file.
//!
//! The derived loader merges a configuration file at its root and does not
//! read TOML sections (issue #195). The init command therefore reads these
//! keys directly and applies them when the environment does not override them.

use camino::Utf8Path;
use ortho_config::toml;

use super::{ConfigStoreError, INIT_SECTION, INIT_SIZE_KEY, INIT_TIER_KEY, read::parse_toml};

/// Documented `[init]` settings read from the configuration file.
///
/// The derived configuration loader merges the file at its root and does not
/// read TOML sections (issue #195), so the init command reads these keys
/// directly and applies them when the environment does not override them.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct InitSettings {
    /// `init.volume_size_gb`, when the file provides a usable value.
    pub volume_size_gb: Option<u32>,
    /// `init.volume_tier`, when the file provides it.
    pub volume_tier: Option<String>,
}

/// Raw `[init]` values, read before the size is validated.
///
/// The init overlay uses these so an environment override can replace the file
/// size before it is validated; only the effective value is checked.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct RawInitSettings {
    /// `init.volume_size_gb` as the integer the file provides.
    pub(crate) volume_size_gb: Option<i64>,
    /// `init.volume_tier`, when the file provides it.
    pub(crate) volume_tier: Option<String>,
}

/// One documented `[init]` field that the configuration file may supply.
///
/// The init overlay uses this to decide, only for a key the file actually
/// contains, whether an environment override makes the file value ineffective.
/// An overridden value is therefore never type-checked: refusing the file would
/// fail a command that has a usable effective value.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum InitField {
    /// `init.volume_size_gb`.
    VolumeSizeGb,
    /// `init.volume_tier`.
    VolumeTier,
}

/// Parses the `[init]` settings from `contents`, validating the size.
///
/// Returns `None` when the document has no `[init]` table.
///
/// # Errors
///
/// Returns [`ConfigStoreError::Parse`] for invalid TOML and
/// [`ConfigStoreError::InvalidStructure`] when the table or a key has the
/// wrong type or an out-of-range size.
pub(super) fn read_init_settings(
    path: &Utf8Path,
    contents: &str,
) -> Result<Option<InitSettings>, ConfigStoreError> {
    read_raw_init_settings(path, contents, &|_: InitField| false)?
        .map(|raw| raw.into_settings(path))
        .transpose()
}

/// Parses the `[init]` settings from `contents` without range-checking the
/// size.
///
/// Returns `None` when the document has no `[init]` table. A key the file
/// supplies and `is_overridden` reports as replaced is decoded leniently: a
/// value with the wrong type is read as absent, because the environment value
/// supersedes it. `is_overridden` is not consulted for an absent key, so a file
/// that supplies no value never needs the environment to be enumerated.
///
/// # Errors
///
/// Returns [`ConfigStoreError::Parse`] for invalid TOML and
/// [`ConfigStoreError::InvalidStructure`] when the table or an effective key
/// has the wrong type. An integer size outside the `u32` range is kept as its
/// raw value, because the caller may replace it with an environment override.
pub(super) fn read_raw_init_settings(
    path: &Utf8Path,
    contents: &str,
    is_overridden: &dyn Fn(InitField) -> bool,
) -> Result<Option<RawInitSettings>, ConfigStoreError> {
    let value = parse_toml(path, contents)?;
    let table = value
        .as_table()
        .ok_or_else(|| ConfigStoreError::InvalidStructure {
            path: path.to_path_buf(),
            message: String::from("configuration root is not a table"),
        })?;
    let Some(raw_section) = table.get(INIT_SECTION) else {
        return Ok(None);
    };
    let init_table = raw_section
        .as_table()
        .ok_or_else(|| ConfigStoreError::InvalidStructure {
            path: path.to_path_buf(),
            message: format!("[{INIT_SECTION}] must be a table"),
        })?;
    let size_overridden =
        init_table.contains_key(INIT_SIZE_KEY) && is_overridden(InitField::VolumeSizeGb);
    let tier_overridden =
        init_table.contains_key(INIT_TIER_KEY) && is_overridden(InitField::VolumeTier);
    Ok(Some(RawInitSettings {
        volume_size_gb: read_init_size(path, init_table, size_overridden)?,
        volume_tier: read_init_tier(path, init_table, tier_overridden)?,
    }))
}

impl RawInitSettings {
    /// Converts the raw size into the documented settings.
    ///
    /// # Errors
    ///
    /// Returns `InvalidStructure` when the size is negative or exceeds the
    /// `u32` range.
    fn into_settings(self, path: &Utf8Path) -> Result<InitSettings, ConfigStoreError> {
        let volume_size_gb = self
            .volume_size_gb
            .map(u32::try_from)
            .transpose()
            .map_err(|_| ConfigStoreError::InvalidStructure {
                path: path.to_path_buf(),
                message: format!("{INIT_SECTION}.{INIT_SIZE_KEY} is out of range"),
            })?;
        Ok(InitSettings {
            volume_size_gb,
            volume_tier: self.volume_tier,
        })
    }
}

/// Reads `init.volume_size_gb` as a raw integer.
///
/// A value that the environment overrides is read leniently, because it has no
/// effect; any other value must be an integer. Range validation is left to the
/// caller so an environment override can replace the file value before it is
/// validated.
///
/// # Errors
///
/// Returns `InvalidStructure` when an effective value is not an integer.
fn read_init_size(
    path: &Utf8Path,
    section: &toml::value::Table,
    is_overridden: bool,
) -> Result<Option<i64>, ConfigStoreError> {
    let Some(raw) = section.get(INIT_SIZE_KEY) else {
        return Ok(None);
    };
    if is_overridden {
        return Ok(raw.as_integer());
    }
    raw.as_integer()
        .map(Some)
        .ok_or_else(|| ConfigStoreError::InvalidStructure {
            path: path.to_path_buf(),
            message: format!("{INIT_SECTION}.{INIT_SIZE_KEY} must be an integer"),
        })
}

/// Reads `init.volume_tier` as text.
///
/// A value that the environment overrides is read leniently, because it has no
/// effect; any other value must be a string.
///
/// # Errors
///
/// Returns `InvalidStructure` when an effective value is not a string.
fn read_init_tier(
    path: &Utf8Path,
    section: &toml::value::Table,
    is_overridden: bool,
) -> Result<Option<String>, ConfigStoreError> {
    let Some(raw) = section.get(INIT_TIER_KEY) else {
        return Ok(None);
    };
    if is_overridden {
        return Ok(raw.as_str().map(str::to_owned));
    }
    raw.as_str()
        .map(|tier| Some(tier.to_owned()))
        .ok_or_else(|| ConfigStoreError::InvalidStructure {
            path: path.to_path_buf(),
            message: format!("{INIT_SECTION}.{INIT_TIER_KEY} must be a string"),
        })
}
