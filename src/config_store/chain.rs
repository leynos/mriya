//! Effective document resolution across an `extends` chain.
//!
//! The typed loader follows `extends` and merges an ancestor-first chain.
//! The store's read-only lookups and locked replacement check must see the
//! same effective values, so they merge the chain through the shared loader
//! rather than reading only the selected leaf file.

use std::path::Path;

use camino::Utf8Path;
use ortho_config::{declarative::merge_value, load_config_file_as_chain, toml};

use super::ConfigStoreError;

/// Loads the effective TOML document for `path`, merging its `extends` chain.
///
/// Each layer is merged ancestor-first so a child key overrides an inherited
/// one, matching the loader's precedence. The `extends` key itself is removed
/// by the chain loader and never appears in the result.
///
/// # Parameters
///
/// - `path`: display path used in diagnostics when the chain cannot be read.
/// - `native`: native path of the selected file; reading through it preserves non-UTF-8 paths that
///   the display path cannot represent.
///
/// # Returns
///
/// The merged document, or `None` when `native` does not exist.
///
/// # Errors
///
/// Returns [`ConfigStoreError::Parse`] when the chain cannot be read, parsed,
/// or represented as TOML.
pub(super) fn load_effective_toml(
    path: &Utf8Path,
    native: &Path,
) -> Result<Option<toml::Value>, ConfigStoreError> {
    let chain = load_config_file_as_chain(native).map_err(|err| ConfigStoreError::Parse {
        path: path.to_path_buf(),
        message: err.to_string(),
    })?;
    let Some(chain) = chain else {
        return Ok(None);
    };
    let mut merged = serde_json::Value::Object(serde_json::Map::new());
    for (value, _origin) in chain.values {
        merge_value(&mut merged, value);
    }
    toml::Value::try_from(merged)
        .map(Some)
        .map_err(|err| ConfigStoreError::Parse {
            path: path.to_path_buf(),
            message: err.to_string(),
        })
}
