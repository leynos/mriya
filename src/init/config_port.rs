//! Port for reading and publishing the configured default volume ID.
//!
//! The init workflow depends on this domain vocabulary rather than the
//! configuration store's filesystem error type. Adapters translate store
//! outcomes into [`VolumeConfigOutcome`] and [`VolumeConfigError`], so policy
//! decisions such as whether a volume may be rolled back stay in the domain.

use camino::Utf8PathBuf;
use thiserror::Error;

/// Outcome of publishing a new default volume ID.
///
/// A write that reached the file but could not be confirmed durable is a
/// distinct outcome rather than an error: the file may already name the new
/// volume, so the domain keeps the created volume instead of rolling it back.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum VolumeConfigOutcome {
    /// The configuration was updated and flushed durably.
    Published(Utf8PathBuf),
    /// The configuration may name the new volume, but durability was not
    /// confirmed.
    Unconfirmed(Utf8PathBuf),
}

impl VolumeConfigOutcome {
    /// Returns the configuration path the write targeted.
    #[must_use]
    pub const fn path(&self) -> &Utf8PathBuf {
        match self {
            Self::Published(path) | Self::Unconfirmed(path) => path,
        }
    }
}

/// Errors raised while reading or publishing the configured volume ID.
#[derive(Clone, Debug, Eq, PartialEq, Error)]
pub enum VolumeConfigError {
    /// No configuration file candidates were discovered.
    #[error("no configuration file candidates were discovered")]
    NoCandidates,
    /// The selected configuration path is not valid UTF-8.
    #[error("cannot update the selected configuration file: its path is not valid UTF-8")]
    NonUtf8Path,
    /// The selected configuration file is not TOML.
    #[error("cannot update {path}: only TOML configuration files are supported (found {format})")]
    UnsupportedFormat {
        /// Configuration file that would have been edited.
        path: Utf8PathBuf,
        /// File extension the store found.
        format: String,
    },
    /// Discovery could not provide a safe target.
    #[error("cannot use the selected configuration file: {message}")]
    Selection {
        /// Diagnostic produced by the discovery loader.
        message: String,
    },
    /// A filesystem operation failed.
    #[error("failed to access {path}: {message}")]
    Access {
        /// Path that could not be accessed.
        path: Utf8PathBuf,
        /// Human-readable error message.
        message: String,
    },
    /// Existing TOML could not be parsed.
    #[error("failed to parse {path}: {message}")]
    Parse {
        /// Path that could not be parsed.
        path: Utf8PathBuf,
        /// Human-readable error message.
        message: String,
    },
    /// Existing TOML has an unexpected structure.
    #[error("invalid configuration in {path}: {message}")]
    InvalidStructure {
        /// Path that had invalid content.
        path: Utf8PathBuf,
        /// Human-readable error message.
        message: String,
    },
    /// A volume ID is already configured and overwrite was not requested.
    #[error("default volume ID already configured as {volume_id}")]
    AlreadyConfigured {
        /// Volume identifier already present in configuration.
        volume_id: String,
    },
    /// Another writer changed the configured volume ID after it was checked.
    #[error(
        "the configuration at {path} changed from volume {expected:?} to {actual:?} after it was checked"
    )]
    ChangedSinceCheck {
        /// Configuration path that changed.
        path: Utf8PathBuf,
        /// Value that passed the earlier check, or `None` for an absent file.
        expected: Option<String>,
        /// Value found under the lock.
        actual: Option<String>,
    },
    /// The path is a symbolic link.
    #[error(
        "refusing to update {path}: it is a symbolic link; point the discovery path at the real file"
    )]
    Symlinked {
        /// Configuration path that is a symbolic link.
        path: Utf8PathBuf,
    },
    /// Replacing the file would change its owner.
    #[error("refusing to replace {path}: the update would change the file's owner")]
    OwnershipChanged {
        /// Configuration path whose owner would change.
        path: Utf8PathBuf,
    },
    /// Replacing the file would change its group and drop access.
    #[error(
        "refusing to replace {path}: the update would change the file's group and drop existing group access"
    )]
    GroupChanged {
        /// Configuration path whose group would change.
        path: Utf8PathBuf,
    },
    /// Native ACLs cannot be preserved on this platform.
    #[error(
        "refusing to replace {path}: native ACLs cannot be preserved on this platform, or the file grants group or other access that the replacement cannot preserve"
    )]
    AccessControlUnsupported {
        /// Configuration path whose ACLs would be lost.
        path: Utf8PathBuf,
    },
    /// A checked replacement cannot be serialized on this platform.
    #[error(
        "refusing to replace {path}: this platform cannot serialize the checked update with an advisory file lock"
    )]
    ForcedReplacementUnsupported {
        /// Configuration path whose checked update was refused.
        path: Utf8PathBuf,
    },
}

/// Configuration state a checked write is bound to.
///
/// A checked replacement must publish only when the file still holds the value
/// the caller examined. An unbound write skips that comparison.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ExpectedPrevious<'a> {
    /// The write does not depend on the previously checked value.
    Unbound,
    /// The configuration must not contain a volume ID.
    Absent,
    /// The configuration must contain exactly this volume ID.
    Configured(&'a str),
}

impl ExpectedPrevious<'_> {
    /// Returns whether this expectation requires a value comparison.
    #[must_use]
    pub const fn is_bound(&self) -> bool { !matches!(self, Self::Unbound) }

    /// Returns whether `actual` is the configuration state this expectation
    /// requires.
    #[must_use]
    pub fn is_satisfied_by(&self, actual: Option<&str>) -> bool {
        match self {
            Self::Unbound => true,
            Self::Absent => actual.is_none(),
            Self::Configured(expected) => actual.is_some_and(|value| value == *expected),
        }
    }

    /// Returns the expected volume ID when the expectation names one.
    #[must_use]
    pub fn expected_id(&self) -> Option<String> {
        match self {
            Self::Configured(expected) => Some((*expected).to_owned()),
            Self::Unbound | Self::Absent => None,
        }
    }
}

/// Reads and publishes the configured default volume ID.
pub trait ConfigWriter {
    /// Returns the currently configured volume ID, if present.
    ///
    /// A read-only lookup follows a symbolic link and an `extends` chain the
    /// way the loader does; the write path still refuses a link.
    ///
    /// # Errors
    ///
    /// Returns [`VolumeConfigError`] when the configuration file cannot be
    /// accessed or parsed.
    fn current_volume_id(&self) -> Result<Option<String>, VolumeConfigError>;

    /// Checks that the configuration file can be replaced before allocation.
    ///
    /// The init workflow calls this before its first provider call so a write
    /// target that the final replacement will refuse, such as a symbolic link,
    /// does not provision and format a volume first.
    ///
    /// # Returns
    ///
    /// `Ok(())` when the target passes the checks the write path would apply.
    ///
    /// # Errors
    ///
    /// Returns [`VolumeConfigError`] for the same selection, format, symlink,
    /// or access failures the write path reports.
    fn preflight_write(&self) -> Result<(), VolumeConfigError>;

    /// Writes the volume ID to the configuration file.
    ///
    /// # Parameters
    ///
    /// - `volume_id`: identifier to record; surrounding whitespace is trimmed.
    /// - `force`: replaces a value already configured instead of refusing.
    /// - `expected_previous`: binds the write to the value the caller checked:
    ///   [`ExpectedPrevious::Unbound`] leaves it unbound, [`ExpectedPrevious::Absent`] requires
    ///   that no volume ID is configured (an existing file without one is updated), and
    ///   [`ExpectedPrevious::Configured`] requires that ID. The comparison happens under the lock,
    ///   so a concurrent edit cannot slip an unchecked volume past the writer. This platform
    ///   refuses a bound write when it cannot provide that lock.
    ///
    /// # Returns
    ///
    /// Whether the configuration was published durably, or may name the new
    /// volume without confirmed durability.
    ///
    /// # Errors
    ///
    /// Returns [`VolumeConfigError`] when reading or updating configuration
    /// content fails, or when the file no longer holds `expected_previous`.
    fn write_volume_id(
        &self,
        volume_id: &str,
        force: bool,
        expected_previous: ExpectedPrevious<'_>,
    ) -> Result<VolumeConfigOutcome, VolumeConfigError>;
}
