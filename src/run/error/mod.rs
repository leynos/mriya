//! Errors and structured cleanup reporting for the run workflow.
//!
//! Kept apart from the orchestrator so the failure vocabulary is reviewable in
//! one place. A cleanup failure must not hide the failure that triggered it,
//! nor the remote command's own status, so the types here keep all three parts
//! — primary error, completed remote output, and typed cleanup failure with
//! residual resource identifiers — for the CLI to print together.

use thiserror::Error;

use super::ObservedRun;
pub use super::cancel_error::RunCancellation;
use crate::{readiness::AccessReadinessFailure, run_control::StopReason, sync::SyncError};

mod warning;
use warning::describe_completion;
pub use warning::{RunOutcome, RunWarning};

mod cleanup_failure;
pub use cleanup_failure::RunCleanupFailure;

/// Errors surfaced while performing a remote run.
#[derive(Debug, Error)]
pub enum RunError<BackendError>
where
    BackendError: std::error::Error + 'static,
{
    /// Raised when provisioning a new instance fails.
    #[error("failed to create instance: {message}")]
    Provision {
        /// Human-readable description of the provisioning failure.
        message: String,
        /// Underlying provider-specific error.
        #[source]
        source: BackendError,
    },
    /// Raised when a run stops because of a signal or its finite time budget.
    #[error("run stopped: {message}")]
    Stopped {
        /// First stop reason, which decides the CLI exit status.
        reason: StopReason,
        /// Human-readable description, including teardown notes when present.
        message: String,
    },
    /// Raised when the remote workload's result could not be verified.
    #[error("remote workload transport failed: {message}")]
    Transport {
        /// Human-readable description of why completion could not be verified.
        message: String,
        /// Underlying transport or protocol error.
        #[source]
        source: SyncError,
    },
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
    /// Raised when teardown fails after the workload completed.
    ///
    /// The workload's own result and warnings are carried so the presentation
    /// layer can report the remote exit status and notes even though the
    /// process still exits with a failure. The source is boxed because the
    /// failure may come either from the provider's destroy call or from
    /// ownership-aware cleanup, which reports a
    /// [`crate::cleanup::CleanupFailure`] rather than a backend error.
    #[error("failed to destroy instance: {source}")]
    Teardown {
        /// The completed workload, when the teardown followed successful work.
        ///
        /// `None` when a caller tears down an instance it never ran work on,
        /// as the benchmark's split lifecycle does. Boxed because the workload
        /// output is large and this error travels by value through the CLI.
        completed: Option<Box<ObservedRun>>,
        /// The provider or cleanup error that stopped teardown.
        #[source]
        source: Box<dyn std::error::Error + Send + Sync>,
        /// Non-fatal notes gathered before and during teardown, such as a
        /// cache volume that could not be unmounted.
        warnings: Vec<RunWarning>,
    },
    /// Raised when teardown could not confirm the instance is gone, either
    /// because a cache detach failed or because its own budget expired.
    ///
    /// The instance is deliberately retained rather than risking the cache
    /// volume, or because the cleanup attempt did not complete in time. The
    /// message names the residual resources so an operator can sweep them.
    #[error("failed to tear down instance: {message}{status}", status = describe_completion(completed.as_deref()))]
    TeardownRetained {
        /// Why cleanup stopped, including any residual resource identifiers.
        message: String,
        /// The completed workload, when teardown followed successful work.
        completed: Option<Box<ObservedRun>>,
        /// The first stop reason, when the primary outcome was a stop.
        reason: Option<StopReason>,
    },
    /// Raised when ownership-aware cleanup cannot verify its postconditions.
    ///
    /// The wrapper is its own source, so a chain walker reaches the typed
    /// [`crate::cleanup::CleanupFailure`] rather than stopping at the outer
    /// error. `Display` is the wrapper's message, which already renders the
    /// primary error.
    #[error("{failure}")]
    Cleanup {
        /// Everything known when cleanup could not verify its postconditions.
        #[source]
        failure: Box<RunCleanupFailure<BackendError>>,
    },
    /// Raised when a signal interrupted the run.
    ///
    /// The variant is distinct so the CLI can exit 130 or 143 rather than 1.
    #[error("{0}")]
    Cancelled(#[source] Box<RunCancellation<BackendError>>),
}

impl<BackendError> RunError<BackendError>
where
    BackendError: std::error::Error + 'static,
{
    /// Builds a provisioning failure from its typed backend error.
    ///
    /// The backend error's rendered text is kept as the message so the
    /// diagnostic stays identical to the provider's own wording while the
    /// source chain still reaches the typed error.
    ///
    /// # Parameters
    ///
    /// - `source`: backend error raised while provisioning the instance.
    ///
    /// # Returns
    ///
    /// A [`RunError::Provision`] carrying `source` and its rendered message.
    #[must_use]
    pub fn provision(source: BackendError) -> Self {
        Self::Provision {
            message: source.to_string(),
            source,
        }
    }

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
            }
            | Self::TeardownRetained {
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
        match self {
            Self::Teardown {
                completed: Some(run),
                ..
            }
            | Self::TeardownRetained {
                completed: Some(run),
                ..
            } => run.output.exit_code,
            // A cleanup failure also preserves the completed output, even
            // though it does not retain the full observed run.
            Self::Cleanup { failure } => {
                failure.output.as_ref().and_then(|output| output.exit_code)
            }
            _ => None,
        }
    }

    /// Returns the first stop reason for a stopped run.
    ///
    /// A cleanup wrapper preserves the primary outcome, so its stop reason is
    /// reported through the wrapper as well; that keeps the CLI's signal or
    /// timeout status intact while the cleanup residue stays visible.
    ///
    /// # Returns
    ///
    /// The recorded stop reason, or `None` when this is not a stopped run.
    #[must_use]
    pub fn stop_reason(&self) -> Option<StopReason> {
        match self {
            Self::Stopped { reason, .. } => Some(*reason),
            Self::TeardownRetained { reason, .. } => *reason,
            Self::Cleanup { failure } => failure.primary.as_deref().and_then(Self::stop_reason),
            _ => None,
        }
    }

    /// Returns whether this failure is a verified workload transport failure.
    ///
    /// A cleanup wrapper around a transport failure still reports transport,
    /// so a lost workload result is not turned into an ordinary remote failure
    /// merely because teardown also had trouble.
    ///
    /// # Returns
    ///
    /// `true` when the failure, or its wrapped primary failure, is a verified
    /// workload transport failure.
    #[must_use]
    pub fn is_transport(&self) -> bool {
        match self {
            Self::Transport { .. } => true,
            Self::Cleanup { failure } => failure.primary.as_deref().is_some_and(Self::is_transport),
            _ => false,
        }
    }

    /// Appends the shared teardown note to this error's own diagnostic.
    ///
    /// The provisioned scope calls this after the handle has passed to
    /// teardown, so a failed teardown is reported beside the original failure
    /// instead of replacing it. A provisioning failure keeps its typed source
    /// and gains the note in its message. Teardown, cleanup, and cancellation
    /// failures already carry their own teardown outcome, so they keep their
    /// existing diagnostic unchanged.
    ///
    /// # Parameters
    ///
    /// - `teardown_error`: the teardown failure note, or `None` when teardown succeeded or did not
    ///   run.
    ///
    /// # Returns
    ///
    /// This error with the note appended to its own diagnostic when one was
    /// supplied.
    #[must_use]
    pub fn with_teardown_note(self, teardown_error: Option<&String>) -> Self {
        let Some(note) = teardown_error else {
            return self;
        };
        let message = crate::teardown::append_teardown_note(self.own_message(), Some(note));
        self.replace_message(message)
    }

    /// Returns this error's own diagnostic message before teardown notes.
    fn own_message(&self) -> String {
        match self {
            Self::Stopped { message, .. }
            | Self::Transport { message, .. }
            | Self::Wait { message, .. }
            | Self::SshReadiness { message, .. }
            | Self::BootstrapTimeout { message }
            | Self::Provisioning { message, .. }
            | Self::ProvisioningTimeout { message }
            | Self::Sync { message, .. }
            | Self::Mount { message, .. }
            | Self::CacheMount { message }
            | Self::Remote { message, .. }
            | Self::TeardownRetained { message, .. } => message.clone(),
            Self::Provision { message, .. } => message.clone(),
            Self::Teardown { .. } | Self::Cleanup { .. } | Self::Cancelled(_) => self.to_string(),
        }
    }

    /// Replaces the error's own diagnostic, preserving variant payloads.
    fn replace_message(self, message: String) -> Self {
        match self {
            Self::Provision { source, .. } => Self::Provision { message, source },
            Self::Stopped { reason, .. } => Self::Stopped { reason, message },
            Self::Transport { source, .. } => Self::Transport { message, source },
            Self::Wait { source, .. } => Self::Wait { message, source },
            Self::SshReadiness { source, .. } => Self::SshReadiness { message, source },
            Self::BootstrapTimeout { .. } => Self::BootstrapTimeout { message },
            Self::Provisioning { source, .. } => Self::Provisioning { message, source },
            Self::ProvisioningTimeout { .. } => Self::ProvisioningTimeout { message },
            Self::Sync { source, .. } => Self::Sync { message, source },
            Self::Mount { source, .. } => Self::Mount { message, source },
            Self::CacheMount { .. } => Self::CacheMount { message },
            Self::Remote { source, .. } => Self::Remote { message, source },
            Self::TeardownRetained {
                completed, reason, ..
            } => Self::TeardownRetained {
                message,
                completed,
                reason,
            },
            other @ (Self::Teardown { .. } | Self::Cleanup { .. } | Self::Cancelled(_)) => other,
        }
    }
}

#[cfg(test)]
mod tests;
