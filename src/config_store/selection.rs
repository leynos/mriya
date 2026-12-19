//! Required-selector validation and UTF-8 path selection for the store.
//!
//! The target path comes from the same discovery outcome that validates the
//! required selector, so a later query cannot redirect a write to a different
//! file. Non-UTF-8 paths are refused because the store edits through
//! `cap_std::fs_utf8`.

use camino::{Utf8Path, Utf8PathBuf};

use super::{ConfigStore, ConfigStoreError, read::path_exists};

impl ConfigStore {
    /// Returns the file discovery loaded, or `None` when no file loaded.
    ///
    /// Required errors are surfaced even when a later candidate loaded, so a
    /// failed non-empty selector stops the store. If no layer loaded but a
    /// candidate recorded an error, the store refuses rather than treating the
    /// error as absence and overwriting that candidate. The path comes from
    /// the same layer, preserving the loaded file's identity. A lossy path
    /// that cannot be represented as UTF-8 is refused before the store
    /// writes.
    ///
    /// # Errors
    ///
    /// Returns [`ConfigStoreError::Selection`] for a required discovery
    /// failure or an optional candidate failure when no layer loaded,
    /// [`ConfigStoreError::NonUtf8Path`] when the loaded path is not valid
    /// UTF-8, or [`ConfigStoreError::Io`] when the selected file vanished
    /// after loading.
    pub(super) fn selected_path(&self) -> Result<Option<Utf8PathBuf>, ConfigStoreError> {
        let outcome = self.discovery.compose_layer();
        if let Some(error) = outcome.required_errors.first() {
            return Err(ConfigStoreError::Selection {
                message: error.to_string(),
            });
        }
        let Some(layer) = outcome.value else {
            if let Some(error) = outcome.optional_errors.first() {
                return Err(ConfigStoreError::Selection {
                    message: error.to_string(),
                });
            }
            return Ok(None);
        };
        let Some(path) = layer.path() else {
            return Err(ConfigStoreError::Selection {
                message: String::from("the loader did not report the selected configuration file"),
            });
        };
        self.validate_selected_path(path)?;
        Ok(Some(path.to_path_buf()))
    }

    /// Rejects a selected path that is lossy or no longer exists.
    ///
    /// The loaded layer carries the path that was read. A lossy rendering
    /// cannot be edited through `cap_std::fs_utf8`, and a path that vanished
    /// after loading would redirect the write to a different file.
    ///
    /// # Errors
    ///
    /// Returns [`ConfigStoreError::NonUtf8Path`] for a lossy rendering, or
    /// [`ConfigStoreError::Io`] when the path no longer exists.
    pub(super) fn validate_selected_path(&self, path: &Utf8Path) -> Result<(), ConfigStoreError> {
        if self.is_lossy_path(path) {
            return Err(ConfigStoreError::NonUtf8Path);
        }
        if path_exists(path)? {
            return Ok(());
        }
        Err(ConfigStoreError::Io {
            path: path.to_path_buf(),
            message: String::from("selected configuration file disappeared after loading"),
        })
    }

    /// Whether `selected` is the lossy rendering of a non-UTF-8 candidate.
    ///
    /// `ConfigDiscovery::candidates` preserves native paths, while
    /// `compose_layer` reports a UTF-8 rendering. A lossy rendering that
    /// matches a native candidate means the store cannot edit that file
    /// without writing a different path.
    pub(super) fn is_lossy_path(&self, selected: &Utf8Path) -> bool {
        self.discovery.candidates().iter().any(|candidate| {
            Utf8PathBuf::from_path_buf(candidate.clone()).is_err()
                && candidate.to_string_lossy() == selected.as_str()
        })
    }
}
