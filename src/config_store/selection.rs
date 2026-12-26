//! Required-selector validation and UTF-8 path selection for the store.
//!
//! The target path comes from the same discovery outcome that validates the
//! required selector, so a later query cannot redirect a write to a different
//! file. Non-UTF-8 paths are refused because the store edits through
//! `cap_std::fs_utf8`.

use std::path::PathBuf;

use camino::{Utf8Path, Utf8PathBuf};

use super::{ConfigStore, ConfigStoreError, read::path_exists};

/// A selected configuration file for a read-only lookup.
pub(super) struct ReadTarget {
    /// Display path, lossy when the native path is not valid UTF-8.
    pub(super) path: Utf8PathBuf,
    /// Native path used to read the file and its inheritance chain.
    pub(super) native: PathBuf,
}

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

    /// Returns the file discovery loaded for a read-only lookup.
    ///
    /// A required selector or a failed optional candidate is reported exactly
    /// as for [`Self::selected_path`]. Unlike the write target, a non-UTF-8
    /// selected path is resolved back to its native candidate so the lookup
    /// reads the file the loader loaded instead of refusing the configuration.
    ///
    /// # Returns
    ///
    /// The selected display path and native path, or `None` when no candidate
    /// loaded.
    ///
    /// # Errors
    ///
    /// Returns [`ConfigStoreError::Selection`] for a discovery failure or
    /// [`ConfigStoreError::Io`] when the selected file disappeared after
    /// loading or a native candidate cannot be identified.
    pub(super) fn selected_read_target(&self) -> Result<Option<ReadTarget>, ConfigStoreError> {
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
        let native = self.native_selected_path(path)?;
        let exists = if self.is_lossy_path(path) {
            native.try_exists().map_err(|err| ConfigStoreError::Io {
                path: path.to_path_buf(),
                message: err.to_string(),
            })?
        } else {
            path_exists(path)?
        };
        if !exists {
            return Err(ConfigStoreError::Io {
                path: path.to_path_buf(),
                message: String::from("selected configuration file disappeared after loading"),
            });
        }
        Ok(Some(ReadTarget {
            path: path.to_path_buf(),
            native,
        }))
    }

    /// Maps a selected display path back to the native candidate to read.
    ///
    /// A UTF-8 path is already native. A lossy rendering matches one or more
    /// non-UTF-8 candidates; the first that loads through the chain loader is
    /// the candidate discovery selected, with the first match as a fallback so
    /// a subsequent load reports the real read error.
    ///
    /// # Errors
    ///
    /// Returns [`ConfigStoreError::Io`] when no non-UTF-8 candidate matches a
    /// selected path classified as lossy.
    fn native_selected_path(&self, selected: &Utf8Path) -> Result<PathBuf, ConfigStoreError> {
        if !self.is_lossy_path(selected) {
            return Ok(selected.as_std_path().to_path_buf());
        }
        let matches: Vec<PathBuf> = self
            .discovery
            .candidates()
            .into_iter()
            .filter(|candidate| {
                Utf8PathBuf::from_path_buf(candidate.clone()).is_err()
                    && candidate.to_string_lossy() == selected.as_str()
            })
            .collect();
        matches
            .iter()
            .find(|candidate| {
                matches!(
                    ortho_config::load_config_file_as_chain(candidate),
                    Ok(Some(_))
                )
            })
            .or_else(|| matches.first())
            .cloned()
            .ok_or_else(|| ConfigStoreError::Io {
                path: selected.to_path_buf(),
                message: String::from(
                    "selected non-UTF-8 configuration path is not in discovery candidates",
                ),
            })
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
