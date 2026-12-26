//! Error types for the init workflow.

use thiserror::Error;

use super::{InitCancellation, InitNote};
use crate::{
    cancel::Signal,
    cleanup::CleanupFailure,
    config::ConfigError,
    config_store::ConfigStoreError,
    readiness::AccessReadinessFailure,
    ssh_access::SshAccessError,
    sync::SyncError,
};

/// Errors raised while loading init configuration.
#[derive(Debug, Error, Eq, PartialEq)]
pub enum InitConfigError {
    /// Raised when configuration parsing fails.
    #[error("init configuration parsing failed: {0}")]
    Parse(String),
    /// Raised when volume size is invalid.
    #[error("volume size must be greater than zero")]
    InvalidVolumeSize,
}

/// Errors raised while preparing an init request.
#[derive(Debug, Error)]
pub enum InitRequestError {
    /// Raised when Scaleway configuration is invalid.
    #[error("scaleway configuration error: {0}")]
    Config(#[from] ConfigError),
    /// Raised when init configuration is invalid.
    #[error("init configuration error: {0}")]
    InitConfig(#[from] InitConfigError),
    /// Raised when building the formatter instance request fails.
    #[error("instance request error: {0}")]
    RequestBuild(String),
    /// Raised when the computed volume name is invalid.
    #[error("volume name must not be empty")]
    InvalidVolumeName,
    /// Raised when the volume size cannot be represented in bytes.
    #[error("volume size is too large to represent")]
    SizeOverflow,
}

/// Kind of failure that stopped initialization.
///
/// A caller uses this to classify the primary failure even when it is wrapped
/// in the volume context that `AfterVolume` adds.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum InitErrorKind {
    /// Configuration update failed.
    Config,
    /// Volume creation failed.
    Volume,
    /// Helper-instance creation failed.
    Provision,
    /// Pre-allocation SSH access was refused.
    SshAccess,
    /// Readiness polling failed.
    Wait,
    /// SSH did not authenticate as the configured user.
    SshReadiness,
    /// Formatting failed.
    Format,
    /// Ownership-aware cleanup failed.
    Cleanup,
    /// The ownership ledger could not record a change.
    Ledger,
    /// A signal interrupted the workflow.
    Cancelled,
}

/// Errors raised while initializing a cache volume.
#[derive(Debug, Error)]
pub enum InitError<BackendError>
where
    BackendError: std::error::Error + 'static,
{
    /// Raised when configuration updates fail.
    #[error("configuration update failed: {0}")]
    Config(#[from] ConfigStoreError),
    /// Raised when the environment supplies a volume ID that a file write
    /// cannot replace.
    #[error(
        "volume ID {value} is set by {variable}; unset it before running init, \
         because init can only update the configuration file"
    )]
    EnvironmentVolumeIdSource {
        /// Environment variable that supplied the value.
        variable: &'static str,
        /// Identifier the environment supplies.
        value: String,
    },
    /// Raised when the volume-ID source is present but holds no value.
    #[error("{variable} is set but blank; unset it or give it a volume ID")]
    BlankVolumeIdSource {
        /// Environment variable that supplied the blank value.
        variable: &'static str,
    },
    /// Raised when a file-backed volume ID is configured and overwriting was
    /// not requested.
    ///
    /// Environment-supplied values take the separate path above, where
    /// `--force` cannot help because a file write cannot replace them.
    #[error(
        "default volume ID already configured as {volume_id} in the configuration file; \
         rerun with --force to replace the file-backed value"
    )]
    FileVolumeAlreadyConfigured {
        /// Identifier recorded in the configuration file.
        volume_id: String,
    },
    /// Raised when a request claims a file-backed volume-ID source but records
    /// no configured ID.
    ///
    /// Only [`crate::InitRequest::new`] can produce that combination; the
    /// request is malformed rather than merely unforced, so the guard refuses
    /// it before anything is created, whatever `--force` says.
    #[error(
        "init request records a file-backed volume-ID source but carries no configured \
         volume ID; build it with InitRequest::from_config_with_source or record the environment source"
    )]
    FileVolumeIdSourceWithoutId,
    /// Raised when the configured SSH access route cannot be prepared or
    /// confirmed before any billable operation.
    #[error("{error}")]
    SshAccess {
        /// Why the pre-allocation SSH access prerequisite or gate refused the
        /// route.
        error: SshAccessError,
    },
    /// Raised when volume creation fails.
    #[error("failed to create volume: {0}")]
    Volume(#[source] BackendError),
    /// Raised when instance creation fails.
    #[error("failed to provision formatter instance: {0}")]
    Provision(#[source] BackendError),
    /// Raised when instance readiness checks fail.
    #[error("instance did not become ready: {message}")]
    Wait {
        /// Human-readable description of the failure.
        message: String,
        /// Provider-specific error.
        #[source]
        source: BackendError,
    },
    /// Raised when SSH does not authenticate as the configured user.
    #[error("SSH readiness failed: {message}")]
    SshReadiness {
        /// Human-readable description of the failure.
        message: String,
        /// Underlying readiness error.
        #[source]
        source: AccessReadinessFailure,
    },
    /// Raised when the shared bootstrap budget expires before TCP readiness.
    #[error("helper did not become TCP-ready within the bootstrap budget: {message}")]
    BootstrapTimeout {
        /// Human-readable description of the failure.
        message: String,
    },
    /// Raised when formatting fails.
    #[error("volume format failed: {message}")]
    Format {
        /// Human-readable description of the failure.
        message: String,
        /// Underlying sync error, if any.
        #[source]
        source: Option<SyncError>,
    },
    /// Raised when ownership-aware cleanup cannot verify its postconditions.
    #[error("{0}")]
    Cleanup(#[source] CleanupFailure),
    /// Raised when the ownership ledger cannot record a change.
    #[error("ownership ledger error: {0}")]
    Ledger(String),
    /// Raised when initialization fails after the new volume was allocated.
    ///
    /// The primary error is preserved, and the note explains what happened to
    /// the volume: deleted before formatting, or retained because formatting
    /// completed and its identifier must reach configuration.
    #[error("{primary} ({note})")]
    AfterVolume {
        /// The primary failure, rendered for the message.
        ///
        /// A self-referential `#[error("{primary}")]` on the typed error makes
        /// the derive's `AsDisplay`/`AsDynError` bounds recurse, so the message
        /// is rendered separately and the typed error is kept in `cause`.
        primary: String,
        /// Kind of the primary failure.
        kind: InitErrorKind,
        /// The typed primary failure, so a caller can inspect its cause.
        ///
        /// The wrapper's `Display` already renders `primary`, so the boxed
        /// error is a source rather than part of the message.
        #[source]
        cause: Option<Box<dyn std::error::Error + Send + Sync>>,
        /// Identifier of the volume created for this run.
        volume_id: String,
        /// Zone that holds the volume.
        zone: String,
        /// Typed note describing what happened to the volume.
        note: Box<InitNote>,
        /// Typed cleanup failure, when cleanup could not verify its
        /// postconditions.
        cleanup: Option<Box<CleanupFailure>>,
    },
    /// Raised when a signal interrupted initialization.
    #[error("{message}")]
    Cancelled {
        /// Typed message naming the signal, the cleanup outcome and the journal.
        message: Box<InitCancellation>,
        /// Signal that requested cancellation.
        signal: Signal,
        /// Typed cleanup failure, when cleanup could not verify its
        /// postconditions.
        cleanup: Option<Box<CleanupFailure>>,
        /// Typed reason recovery is needed, when a journal remains.
        recovery: Option<crate::init::InitRecovery>,
    },
}

impl<BackendError> InitError<BackendError>
where
    BackendError: std::error::Error + 'static,
{
    /// Returns the kind of failure this error reports.
    ///
    /// An `AfterVolume` wrapper reports the kind of the failure it annotates,
    /// so a caller classifies the primary cause rather than the wrapper.
    #[must_use]
    pub const fn kind(&self) -> InitErrorKind {
        match self {
            Self::Config(_)
            | Self::EnvironmentVolumeIdSource { .. }
            | Self::BlankVolumeIdSource { .. }
            | Self::FileVolumeAlreadyConfigured { .. }
            | Self::FileVolumeIdSourceWithoutId => InitErrorKind::Config,
            Self::Volume(_) => InitErrorKind::Volume,
            Self::Provision(_) => InitErrorKind::Provision,
            Self::SshAccess { .. } => InitErrorKind::SshAccess,
            Self::Wait { .. } | Self::BootstrapTimeout { .. } => InitErrorKind::Wait,
            Self::SshReadiness { .. } => InitErrorKind::SshReadiness,
            Self::Format { .. } => InitErrorKind::Format,
            Self::Cleanup(_) => InitErrorKind::Cleanup,
            Self::Ledger(_) => InitErrorKind::Ledger,
            Self::AfterVolume { kind, .. } => *kind,
            Self::Cancelled { .. } => InitErrorKind::Cancelled,
        }
    }
}
