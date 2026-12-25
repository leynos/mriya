//! Errors surfaced while performing a remote run.
//!
//! Kept apart from the orchestrator so the failure vocabulary is reviewable in
//! one place and each variant can say what failed without the reader following
//! a cause chain.

use std::fmt::Display;

use thiserror::Error;

use super::ObservedRun;
use crate::{
    readiness::AccessReadinessFailure,
    ssh_access::SshAccessError,
    sync::SyncError,
    teardown::append_teardown_note,
};

/// Errors surfaced while performing a remote run.
#[derive(Debug, Error)]
pub enum RunError<BackendError>
where
    BackendError: std::error::Error + 'static,
{
    /// Raised when the configured SSH access route cannot be prepared or
    /// confirmed before any billable operation.
    #[error("{error}")]
    SshAccess {
        /// Why the pre-allocation SSH access prerequisite or gate refused the
        /// route.
        error: SshAccessError,
    },
    /// Raised when provisioning a new instance fails.
    #[error("failed to create instance: {0}")]
    Provision(#[source] BackendError),
    /// Raised when the backend does not report the instance reachable over TCP.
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
        source: SyncError,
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
        source: SyncError,
    },
    /// Raised when the cache volume mount cannot be invoked.
    ///
    /// This is distinct from [`RunError::Sync`]: the mount is not part of the
    /// workspace transfer, so reporting it as a sync failure misdirects the
    /// operator. A mount that ran and failed is tolerated; this variant means
    /// the call could not be made at all.
    #[error("cache volume mount failed: {message}")]
    Mount {
        /// Human-readable description of the failure.
        message: String,
        /// Underlying synchronization error.
        #[source]
        source: SyncError,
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
        source: SyncError,
    },
    /// Raised when teardown fails.
    ///
    /// When the workload itself completed, the result is carried so the caller
    /// can report the remote exit status even though the process still exits
    /// with a failure.
    #[error(
        "failed to destroy instance: {source}{status}",
        status = teardown_status_note(completed.as_deref())
    )]
    Teardown {
        /// The completed workload, when the teardown followed successful work.
        ///
        /// `None` when a caller tears down an instance it never ran work on,
        /// as the benchmark's split lifecycle does. Boxed because the workload
        /// output is large and this error travels by value through the CLI.
        completed: Option<Box<ObservedRun>>,
        /// Provider-specific teardown error.
        #[source]
        source: BackendError,
    },
}

impl<BackendError> RunError<BackendError>
where
    BackendError: std::error::Error + 'static,
{
    /// Returns the workload that completed before a teardown failure.
    ///
    /// For example, a run whose remote command exited 7 and whose teardown
    /// then failed returns that completed run here.
    ///
    /// # Returns
    ///
    /// The completed workload, or `None` when the failure was not a teardown
    /// failure or no workload value was available.
    #[must_use]
    pub const fn completed_run(&self) -> Option<&ObservedRun> {
        match self {
            Self::Teardown {
                completed: Some(run),
                ..
            } => Some(run),
            _ => None,
        }
    }

    /// Returns the remote exit status preserved through a teardown failure.
    ///
    /// For example, exit status 7 is returned even though the CLI exits 1
    /// because teardown failed.
    ///
    /// # Returns
    ///
    /// The preserved remote status. `None` means either no workload completed
    /// or the completed workload reported no status.
    #[must_use]
    pub fn exit_code(&self) -> Option<i32> {
        self.completed_run()
            .and_then(|completed| completed.output.exit_code)
    }

    /// Appends the shared teardown note to this error's own diagnostic.
    ///
    /// The provisioned scope calls this after the handle has passed to
    /// teardown, so the note lands on the primary message while the variant
    /// and its source survive. Formatting the note from the base message,
    /// rather than from this error's display, keeps a variant's prefix from
    /// being repeated inside its own field.
    ///
    /// For example, a sync failure whose teardown also failed with
    /// `"network down"` displays as `"workspace sync failed: <reason>
    /// (teardown also failed: network down)"`.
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
            | Self::Provisioning { message, .. }
            | Self::ProvisioningTimeout { message }
            | Self::Sync { message, .. }
            | Self::Mount { message, .. }
            | Self::CacheMount { message }
            | Self::Remote { message, .. } => message.clone(),
            Self::SshAccess { error } => error.to_string(),
            provision @ Self::Provision(_) => provision.to_string(),
            teardown @ Self::Teardown { .. } => teardown.to_string(),
        }
    }

    /// Rebuilds this error with `message` as its diagnostic.
    ///
    /// A provisioning failure and a teardown failure have no work message to
    /// replace and are returned unchanged.
    fn with_message(self, message: String) -> Self {
        match self {
            Self::Wait { source, .. } => Self::Wait { message, source },
            Self::SshReadiness { source, .. } => Self::SshReadiness { message, source },
            Self::BootstrapTimeout { .. } => Self::BootstrapTimeout { message },
            Self::Provisioning { source, .. } => Self::Provisioning { message, source },
            Self::ProvisioningTimeout { .. } => Self::ProvisioningTimeout { message },
            Self::Sync { source, .. } => Self::Sync { message, source },
            Self::Mount { source, .. } => Self::Mount { message, source },
            Self::CacheMount { .. } => Self::CacheMount { message },
            Self::Remote { source, .. } => Self::Remote { message, source },
            access @ Self::SshAccess { .. } => access,
            provision @ Self::Provision(_) => provision,
            teardown @ Self::Teardown { .. } => teardown,
        }
    }
}

/// Describes the status a completed workload reported.
///
/// A teardown failure after a completed workload keeps the status visible even
/// though the CLI exits 1. An absent status uses the same wording as
/// `CliError::MissingExitCode`, so the two paths cannot describe the same
/// condition differently.
fn teardown_status_note(completed: Option<&ObservedRun>) -> String {
    completed.map_or_else(String::new, |run| {
        run.output.exit_code.map_or_else(
            || String::from(" (remote command terminated without an exit status)"),
            |code| format!(" (remote command exited with status {code})"),
        )
    })
}
