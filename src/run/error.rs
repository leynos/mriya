//! Errors raised by the run workflow.
//!
//! Kept apart from the orchestrator so `src/run/mod.rs` reads as the lifecycle
//! and this file reads as the failure vocabulary a caller matches on.

use thiserror::Error;

use crate::provenance::RunStatus;

/// Errors surfaced while performing a remote run.
#[derive(Debug, Error)]
pub enum RunError<BackendError>
where
    BackendError: std::error::Error + 'static,
{
    /// Raised when provisioning a new instance fails.
    #[error("failed to create instance: {0}")]
    Provision(#[source] BackendError),
    /// Raised when the instance does not become reachable over SSH.
    #[error("instance did not become ready: {message}")]
    Wait {
        /// Human-readable description of the failure.
        message: String,
        /// Provider-specific error.
        #[source]
        source: BackendError,
    },
    /// Raised when cloud-init provisioning does not complete.
    #[error("instance provisioning did not complete: {message}")]
    Provisioning {
        /// Human-readable description of the failure.
        message: String,
        /// Underlying synchronization error.
        #[source]
        source: crate::sync::SyncError,
    },
    /// Raised when cloud-init provisioning does not complete before the timeout.
    #[error("instance provisioning did not complete: {message}")]
    ProvisioningTimeout {
        /// Human-readable description of the failure.
        message: String,
    },
    /// Raised when workspace synchronization fails.
    #[error("workspace sync failed: {message}")]
    Sync {
        /// Human-readable description of the failure.
        message: String,
        /// Underlying synchronization error.
        #[source]
        source: crate::sync::SyncError,
    },
    /// Raised when the remote command fails to start.
    #[error("remote command failed to start: {message}")]
    Remote {
        /// Human-readable description of the failure.
        message: String,
        /// Underlying synchronization error.
        #[source]
        source: crate::sync::SyncError,
    },
    /// Raised when teardown fails after the primary operation succeeded.
    #[error("failed to destroy instance: {0}")]
    Teardown(#[source] BackendError),
    /// Raised when a comparison was asked to run with an unusable arm set.
    #[error("invalid comparison: {message}")]
    InvalidCompare {
        /// What about the arm set is unusable.
        message: String,
    },
    /// Raised when a termination signal stopped the run.
    #[error("run interrupted: {message}")]
    Interrupted {
        /// Which step was stopped and why.
        message: String,
    },
    /// Raised when the declared lifetime expired before the run finished.
    #[error("run lifetime expired: {message}")]
    Expired {
        /// Which step was stopped and why.
        message: String,
    },
}

impl<BackendError> RunError<BackendError>
where
    BackendError: std::error::Error + 'static,
{
    /// Returns the manifest status this error records.
    ///
    /// A stop has its own status so a reader can tell an operator interrupt
    /// from a remote failure that happened to arrive at the same time.
    #[must_use]
    pub const fn status(&self) -> RunStatus {
        match self {
            Self::Interrupted { .. } => RunStatus::Interrupted,
            Self::Expired { .. } => RunStatus::Expired,
            Self::Provision(_)
            | Self::Wait { .. }
            | Self::Provisioning { .. }
            | Self::ProvisioningTimeout { .. }
            | Self::Sync { .. }
            | Self::Remote { .. }
            | Self::Teardown(_)
            | Self::InvalidCompare { .. } => RunStatus::Failed,
        }
    }
}
