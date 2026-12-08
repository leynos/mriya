//! Errors raised by the run workflow.
//!
//! Kept apart from the orchestrator so `src/run/mod.rs` reads as the lifecycle
//! and this file reads as the failure vocabulary a caller matches on.

use thiserror::Error;

use crate::{provenance::RunStatus, readiness::AccessReadinessFailure};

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
    #[error("instance did not become TCP-ready within the bootstrap budget: {message}")]
    BootstrapTimeout {
        /// Human-readable description of the failure.
        message: String,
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
    /// Raised when the cache volume mount fails at the SSH transport level.
    ///
    /// A mount that ran and failed is tolerated; this variant means the call
    /// did not complete, so the mount's result is unknown and the connection
    /// cannot be trusted for the sync that follows.
    #[error("cache volume mount failed: {message}")]
    CacheMount {
        /// Human-readable description of the failure.
        message: String,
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
    /// Raised when teardown also fails after the workload already failed.
    ///
    /// Both outcomes are named so the operator sees the workload's status and
    /// the resource that may still be billing.
    #[error("the workload exited with status {exit_code} and teardown also failed: {message}")]
    TeardownAfterWorkload {
        /// Status the workload itself reported.
        exit_code: i32,
        /// Why teardown failed.
        message: String,
    },
    /// Raised when the guest-side deadline wrapper could not run the workload.
    #[error("the guest deadline wrapper failed: {message}")]
    WrapperFailed {
        /// What the wrapper reported.
        message: String,
    },
    /// Raised when the wrapper did not run the workload and teardown also
    /// failed.
    #[error("{reason} and teardown also failed: {message}")]
    TeardownAfterWrapper {
        /// Manifest-safe reason the workload did not run.
        reason: String,
        /// Status the stop records.
        status: RunStatus,
        /// Manifest-safe note about the failed teardown.
        message: String,
    },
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

/// The manifest-safe reason a guest wrapper could not run the workload.
pub(crate) const WRAPPER_FAILED_REASON: &str =
    "the guest deadline wrapper could not run the workload";

/// The manifest-safe note that an instance may still exist after a failed
/// teardown.
pub(crate) const TEARDOWN_FAILED_NOTE: &str = "the instance may still exist";

/// Describes a synchronization failure without command output.
///
/// The manifest must not carry stderr, which can include credentials a hook or
/// tool printed, or a configured path that is not part of the run's identity.
/// The full error remains available to the CLI's own reporter.
pub(crate) fn sync_problem(err: &crate::sync::SyncError) -> String {
    use crate::sync::SyncError;

    match err {
        SyncError::InvalidConfig { field } => format!("invalid sync configuration: {field}"),
        SyncError::HomeUnavailable { .. } => String::from(
            "cannot expand the SSH identity file: HOME is unavailable or not valid UTF-8",
        ),
        SyncError::MissingSource { path } => format!("sync source missing: {path}"),
        SyncError::Spawn { program, .. } => format!("{program} could not start"),
        SyncError::DeadlineExceeded { .. } => String::from("stopped at the declared lifetime"),
        SyncError::CommandFailure {
            program,
            status_text,
            ..
        } => format!("{program} exited with status {status_text}"),
    }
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
            Self::TeardownAfterWrapper { status, .. } => *status,
            // A command the local runner stopped at the shared deadline is an
            // expiry even when it reached the sync or remote-command layer.
            Self::Expired { .. }
            | Self::Sync {
                source: crate::sync::SyncError::DeadlineExceeded { .. },
                ..
            }
            | Self::Remote {
                source: crate::sync::SyncError::DeadlineExceeded { .. },
                ..
            } => RunStatus::Expired,
            Self::Provision(_)
            | Self::Wait { .. }
            | Self::SshReadiness { .. }
            | Self::BootstrapTimeout { .. }
            | Self::Provisioning { .. }
            | Self::ProvisioningTimeout { .. }
            | Self::Sync { .. }
            | Self::CacheMount { .. }
            | Self::Remote { .. }
            | Self::Teardown(_)
            | Self::TeardownAfterWorkload { .. }
            | Self::WrapperFailed { .. }
            | Self::InvalidCompare { .. } => RunStatus::Failed,
        }
    }

    /// Returns a manifest-safe description of this error.
    ///
    /// Provider identities and command output are omitted; the category and
    /// any controlled stop message are enough for a reader to interpret the
    /// manifest without leaking a credential.
    #[must_use]
    pub fn manifest_message(&self) -> String {
        match self {
            Self::Provision(_) => String::from("instance provisioning failed"),
            Self::Wait { .. } => String::from("instance did not become ready"),
            Self::SshReadiness { message, .. }
            | Self::BootstrapTimeout { message }
            | Self::CacheMount { message }
            | Self::WrapperFailed { message }
            | Self::InvalidCompare { message }
            | Self::Interrupted { message }
            | Self::Expired { message } => message.clone(),
            Self::Provisioning { source, .. } => {
                format!("cloud-init provisioning failed: {}", sync_problem(source))
            }
            Self::ProvisioningTimeout { .. } => String::from("cloud-init provisioning timed out"),
            Self::Sync { source, .. } => {
                format!("workspace synchronization failed: {}", sync_problem(source))
            }
            Self::Remote { source, .. } => {
                format!("remote command failed: {}", sync_problem(source))
            }
            Self::Teardown(_) => String::from("instance teardown failed"),
            Self::TeardownAfterWorkload { exit_code, message } => format!(
                "the workload exited with status {exit_code} and teardown also failed: {message}"
            ),
            Self::TeardownAfterWrapper {
                reason, message, ..
            } => format!("{reason}; teardown also failed: {message}"),
        }
    }
}

#[cfg(test)]
#[path = "error_tests.rs"]
mod tests;
