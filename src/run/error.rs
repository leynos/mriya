//! Errors surfaced while performing a remote run.
//!
//! Kept apart from the orchestrator so the failure vocabulary is reviewable in
//! one place and each variant can say what failed without the reader following
//! a cause chain.

use std::fmt::Display;

use thiserror::Error;

use super::ObservedRun;
use crate::{
    provenance::RunStatus,
    readiness::AccessReadinessFailure,
    sync::SyncError,
    teardown::append_teardown_note,
};

/// Errors surfaced while performing a remote run.
#[derive(Debug, Error)]
pub enum RunError<BackendError>
where
    BackendError: std::error::Error + 'static,
{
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
    /// Raised when the guest-side deadline wrapper could not run the workload.
    #[error("the guest deadline wrapper failed: {message}")]
    WrapperFailed {
        /// What the wrapper reported.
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

/// The suffix [`RunError::with_teardown_note`] appends to a diagnostic.
///
/// The appended text repeats a backend error, so it is stripped before a
/// message is recorded: the manifest's own teardown note already says the
/// instance may remain.
const TEARDOWN_NOTE_SUFFIX: &str = " (teardown also failed: ";

/// Describes a synchronization failure without command output.
///
/// The manifest must not carry stderr, which can include credentials a hook or
/// tool printed, or a configured path that is not part of the run's identity.
/// The full error remains available to the CLI's own reporter.
pub(crate) fn sync_problem(err: &SyncError) -> String {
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

    /// Returns the manifest status this error records.
    ///
    /// A stop has its own status so a reader can tell an operator interrupt
    /// from a remote failure that happened to arrive at the same time.
    #[must_use]
    pub const fn status(&self) -> RunStatus {
        match self {
            Self::Interrupted { .. } => RunStatus::Interrupted,
            // A command the local runner stopped at the shared deadline is an
            // expiry even when it reached the sync, mount or remote layer.
            Self::Expired { .. }
            | Self::Sync {
                source: SyncError::DeadlineExceeded { .. },
                ..
            }
            | Self::Mount {
                source: SyncError::DeadlineExceeded { .. },
                ..
            }
            | Self::Remote {
                source: SyncError::DeadlineExceeded { .. },
                ..
            } => RunStatus::Expired,
            Self::Provision(_)
            | Self::Wait { .. }
            | Self::SshReadiness { .. }
            | Self::BootstrapTimeout { .. }
            | Self::Provisioning { .. }
            | Self::ProvisioningTimeout { .. }
            | Self::Sync { .. }
            | Self::Mount { .. }
            | Self::CacheMount { .. }
            | Self::Remote { .. }
            | Self::Teardown { .. }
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
            // The readiness and mount diagnostics are adapter text: an SSH
            // failure quotes the identity it attempted, and a transport
            // failure quotes stderr. Neither belongs in the saved record, so
            // the manifest names the failed step and the CLI keeps the detail.
            Self::SshReadiness { .. } => String::from("SSH readiness failed"),
            Self::CacheMount { .. } => {
                String::from("cache volume mount failed: the SSH call did not complete")
            }
            Self::BootstrapTimeout { message }
            | Self::WrapperFailed { message }
            | Self::InvalidCompare { message } => message.clone(),
            // A stop's own text is controlled, but `with_teardown_note` may
            // have appended a backend diagnostic to it. The manifest note
            // already records that teardown failed, so the provider text is
            // dropped here rather than copied into the saved outcome.
            Self::Interrupted { message } | Self::Expired { message } => {
                without_teardown_note(message)
            }
            Self::Provisioning { source, .. } => {
                format!("cloud-init provisioning failed: {}", sync_problem(source))
            }
            Self::ProvisioningTimeout { .. } => String::from("cloud-init provisioning timed out"),
            Self::Sync { source, .. } => {
                format!("workspace synchronization failed: {}", sync_problem(source))
            }
            Self::Mount { source, .. } => {
                format!("cache volume mount failed: {}", sync_problem(source))
            }
            Self::Remote { source, .. } => {
                format!("remote command failed: {}", sync_problem(source))
            }
            Self::Teardown { completed, .. } => teardown_manifest_message(completed.as_deref()),
        }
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
            | Self::Remote { message, .. }
            | Self::WrapperFailed { message }
            | Self::InvalidCompare { message }
            | Self::Interrupted { message }
            | Self::Expired { message } => message.clone(),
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
            Self::WrapperFailed { .. } => Self::WrapperFailed { message },
            Self::InvalidCompare { .. } => Self::InvalidCompare { message },
            Self::Interrupted { .. } => Self::Interrupted { message },
            Self::Expired { .. } => Self::Expired { message },
            provision @ Self::Provision(_) => provision,
            teardown @ Self::Teardown { .. } => teardown,
        }
    }
}

/// Removes an appended teardown note from a controlled stop message.
///
/// `with_teardown_note` formats `"<message> (teardown also failed: <source>)"`.
/// Everything from that suffix on is a backend diagnostic, so the manifest
/// keeps only the part before it.
fn without_teardown_note(message: &str) -> String {
    message
        .split_once(TEARDOWN_NOTE_SUFFIX)
        .map_or_else(|| message.to_owned(), |(own, _)| own.to_owned())
}

/// Describes a teardown failure without provider text.
///
/// The remote exit status is safe to record; the provider's error text is not,
/// because it can carry request identifiers or credentials.
fn teardown_manifest_message(completed: Option<&ObservedRun>) -> String {
    completed.map_or_else(
        || String::from("instance teardown failed"),
        |run| {
            run.output.exit_code.map_or_else(
                || String::from("instance teardown failed after the workload"),
                |code| {
                    format!("instance teardown failed after the workload exited with status {code}")
                },
            )
        },
    )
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

#[cfg(test)]
#[path = "error_tests.rs"]
mod tests;
