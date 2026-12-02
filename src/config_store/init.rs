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
    /// `init.volume_size_gb`, when the file provides it.
    pub volume_size_gb: Option<u32>,
    /// `init.volume_tier`, when the file provides it.
    pub volume_tier: Option<String>,
}

/// Parses the `[init]` settings from `contents`.
///
/// Returns `None` when the document has no `[init]` table.
///
/// # Errors
///
/// Returns [`ConfigStoreError::Parse`] for invalid TOML and
/// [`ConfigStoreError::InvalidStructure`] when the table or a key has the
/// wrong type.
pub(super) fn read_init_settings(
    path: &Utf8Path,
    contents: &str,
) -> Result<Option<InitSettings>, ConfigStoreError> {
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
    Ok(Some(InitSettings {
        volume_size_gb: read_init_size(path, init_table)?,
        volume_tier: read_init_tier(path, init_table)?,
    }))
}

/// Reads `init.volume_size_gb` as a non-negative integer that fits `u32`.
///
/// # Errors
///
/// Returns `InvalidStructure` when the value is not an integer or exceeds the
/// type's range.
fn read_init_size(
    path: &Utf8Path,
    section: &toml::value::Table,
) -> Result<Option<u32>, ConfigStoreError> {
    let Some(raw) = section.get(INIT_SIZE_KEY) else {
        return Ok(None);
    };
    let number = raw
        .as_integer()
        .ok_or_else(|| ConfigStoreError::InvalidStructure {
            path: path.to_path_buf(),
            message: format!("{INIT_SECTION}.{INIT_SIZE_KEY} must be an integer"),
        })?;
    u32::try_from(number)
        .map(Some)
        .map_err(|_| ConfigStoreError::InvalidStructure {
            path: path.to_path_buf(),
            message: format!("{INIT_SECTION}.{INIT_SIZE_KEY} is out of range"),
        })
}

/// Reads `init.volume_tier` as text.
///
/// # Errors
///
/// Returns `InvalidStructure` when the value is not a string.
fn read_init_tier(
    path: &Utf8Path,
    section: &toml::value::Table,
) -> Result<Option<String>, ConfigStoreError> {
    let Some(raw) = section.get(INIT_TIER_KEY) else {
        return Ok(None);
    };
    raw.as_str()
        .map(|tier| Some(tier.to_owned()))
        .ok_or_else(|| ConfigStoreError::InvalidStructure {
            path: path.to_path_buf(),
            message: format!("{INIT_SECTION}.{INIT_TIER_KEY} must be a string"),
        })
}
