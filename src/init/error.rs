//! Error types for the init workflow.

use std::fmt::Display;

use thiserror::Error;

use crate::{
    config::ConfigError,
    config_store::ConfigStoreError,
    readiness::AccessReadinessFailure,
    ssh_access::SshAccessError,
    sync::SyncError,
    teardown::append_teardown_note,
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
    /// Raised when volume detachment fails.
    #[error("failed to detach volume: {message}")]
    Detach {
        /// Human-readable description of the failure.
        message: String,
        /// Provider-specific error.
        #[source]
        source: BackendError,
    },
    /// Raised when teardown fails after formatting succeeds.
    #[error("failed to destroy formatter instance: {0}")]
    Teardown(#[source] BackendError),
}

impl<BackendError> InitError<BackendError>
where
    BackendError: std::error::Error + 'static,
{
    /// Appends the shared teardown note to this error's own diagnostic.
    ///
    /// The provisioned scope calls this after the handle has passed to
    /// teardown, so the note lands on the primary message while the variant
    /// and its source survive. Formatting the note from the base message,
    /// rather than from this error's display, keeps a variant's prefix from
    /// being repeated inside its own field.
    pub(crate) fn with_teardown_note<D: Display>(self, teardown: Option<&D>) -> Self {
        let message = append_teardown_note(self.base_message(), teardown);
        self.with_message(message)
    }

    /// Returns the diagnostic this variant carries before its prefix.
    fn base_message(&self) -> String {
        match self {
            Self::Wait { message, .. }
            | Self::SshReadiness { message, .. }
            | Self::BootstrapTimeout { message }
            | Self::Format { message, .. }
            | Self::Detach { message, .. } => message.clone(),
            other @ (Self::Config(_)
            | Self::EnvironmentVolumeIdSource { .. }
            | Self::BlankVolumeIdSource { .. }
            | Self::FileVolumeAlreadyConfigured { .. }
            | Self::FileVolumeIdSourceWithoutId
            | Self::SshAccess { .. }
            | Self::Volume(_)
            | Self::Provision(_)
            | Self::Teardown(_)) => other.to_string(),
        }
    }

    /// Rebuilds this error with `message` as its diagnostic.
    ///
    /// A variant that carries no work message is returned unchanged.
    fn with_message(self, message: String) -> Self {
        match self {
            Self::Wait { source, .. } => Self::Wait { message, source },
            Self::SshReadiness { source, .. } => Self::SshReadiness { message, source },
            Self::BootstrapTimeout { .. } => Self::BootstrapTimeout { message },
            Self::Format { source, .. } => Self::Format { message, source },
            Self::Detach { source, .. } => Self::Detach { message, source },
            other @ (Self::Config(_)
            | Self::EnvironmentVolumeIdSource { .. }
            | Self::BlankVolumeIdSource { .. }
            | Self::FileVolumeAlreadyConfigured { .. }
            | Self::FileVolumeIdSourceWithoutId
            | Self::SshAccess { .. }
            | Self::Volume(_)
            | Self::Provision(_)
            | Self::Teardown(_)) => other,
        }
    }
}
