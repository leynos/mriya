//! Errors raised while updating the configuration document.

use camino::Utf8PathBuf;
use thiserror::Error;

/// Errors raised while updating the configuration file.
#[derive(Debug, Error)]
pub enum ConfigStoreError {
    /// Raised when no configuration candidates are available.
    #[error("no configuration file candidates were discovered")]
    NoCandidates,
    /// Raised when file system operations fail.
    #[error("failed to access {path}: {message}")]
    Io {
        /// Path that could not be accessed.
        path: Utf8PathBuf,
        /// Human-readable error message.
        message: String,
    },
    /// Raised when parsing existing TOML content fails.
    #[error("failed to parse {path}: {message}")]
    Parse {
        /// Path that could not be parsed.
        path: Utf8PathBuf,
        /// Human-readable error message.
        message: String,
    },
    /// Raised when existing TOML has an unexpected structure.
    #[error("invalid configuration in {path}: {message}")]
    InvalidStructure {
        /// Path that had invalid content.
        path: Utf8PathBuf,
        /// Human-readable error message.
        message: String,
    },
    /// Raised when a volume ID is already configured and overwrite is disabled.
    #[error("default volume ID already configured as {volume_id}")]
    VolumeAlreadyConfigured {
        /// Volume identifier already present in configuration.
        volume_id: String,
    },
    /// Raised when another writer changed the configured volume ID after
    /// this run's legacy check.
    #[error(
        "the configuration at {path} changed from volume {expected:?} to {actual:?} after it was checked"
    )]
    VolumeChangedSinceCheck {
        /// Configuration path that changed.
        path: Utf8PathBuf,
        /// Value that passed the earlier check, or `None` for an absent file.
        expected: Option<String>,
        /// Value found under the lock.
        actual: Option<String>,
    },
    /// Raised when the discovered configuration file is not TOML.
    ///
    /// The loader can read YAML and JSON5, but this store only edits TOML, so
    /// it refuses rather than parsing another format as TOML and reporting a
    /// misleading syntax error.
    #[error("cannot update {path}: only TOML configuration files are supported (found {format})")]
    UnsupportedFormat {
        /// Configuration file that would have been edited.
        path: Utf8PathBuf,
        /// File extension the store found.
        format: String,
    },
    /// Raised when discovery cannot provide a safe target.
    ///
    /// A non-empty `MRIYA_CONFIG_PATH` is a required selector; its failure is
    /// reported even when a later candidate loads. The store also refuses when
    /// no layer loaded but a candidate recorded an error, because treating
    /// that error as absence could overwrite the failed file.
    #[error("cannot use the selected configuration file: {message}")]
    Selection {
        /// Diagnostic produced by the discovery loader.
        message: String,
    },
    /// Raised when the selected configuration path is not valid UTF-8.
    ///
    /// The store edits files through `cap_std::fs_utf8`, so it cannot
    /// represent such a path. Refusing is safer than writing a lossy path
    /// that may name a different file.
    #[error("cannot update the selected configuration file: its path is not valid UTF-8")]
    NonUtf8Path,
    /// Raised when a bound replacement needs a lock this platform cannot give.
    ///
    /// `expected_previous` binds the write to the value the caller checked, so
    /// the check and the publication must be serialized. Where no advisory
    /// file lock is available, publishing without that serialization could
    /// overwrite a concurrent writer's update, so the bound write is refused
    /// instead.
    #[error(
        "refusing to replace {path}: this platform cannot serialize the checked update with an advisory file lock"
    )]
    ForcedReplacementUnsupported {
        /// Configuration path whose checked update was refused.
        path: Utf8PathBuf,
    },
    /// Raised when replacing the file would change its owner.
    #[error("refusing to replace {path}: the update would change the file's owner")]
    OwnershipChanged {
        /// Configuration path whose owner would change.
        path: Utf8PathBuf,
    },
    /// Raised when replacing the file would change its group and drop access.
    #[error(
        "refusing to replace {path}: the update would change the file's group and drop existing group access"
    )]
    GroupChanged {
        /// Configuration path whose group would change.
        path: Utf8PathBuf,
    },
    /// Raised when the written configuration could not be flushed to disk.
    #[error(
        "the configuration at {path} was written but could not be flushed to disk; verify it before relying on the new volume ID"
    )]
    NotDurable {
        /// Configuration path that may not be durable.
        path: Utf8PathBuf,
    },
    /// Raised when native ACLs cannot be preserved on this platform.
    #[error(
        "refusing to replace {path}: native ACLs cannot be preserved on this platform, or the file grants group or other access that the replacement cannot preserve"
    )]
    AccessControlUnsupported {
        /// Configuration path whose ACLs would be lost.
        path: Utf8PathBuf,
    },
    /// Raised when the configuration path is a symbolic link.
    #[error(
        "refusing to update {path}: it is a symbolic link; point the discovery path at the real file"
    )]
    Symlinked {
        /// Configuration path that is a symbolic link.
        path: Utf8PathBuf,
    },
}
