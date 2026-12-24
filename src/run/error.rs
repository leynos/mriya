//! Errors surfaced while performing a remote run.
//!
//! Kept apart from the orchestrator so the failure vocabulary is reviewable in
//! one place and each variant can say what failed without the reader following
//! a cause chain.

use thiserror::Error;

use super::ObservedRun;
use crate::{readiness::AccessReadinessFailure, sync::SyncError};

/// Errors surfaced while performing a remote run.
#[derive(Debug, Error)]
pub enum RunError<BackendError>
where
    BackendError: std::error::Error + 'static,
{
    /// Raised when provisioning a new instance fails.
    #[error("failed to create instance: {0}")]
    Provision(#[source] Box<BackendError>),
    /// Raised when the backend does not report the instance reachable over TCP.
    #[error("instance did not become ready: {message}")]
    Wait {
        /// Human-readable description of the failure.
        message: String,
        /// Provider-specific error.
        #[source]
        source: Box<BackendError>,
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
    /// Raised when a configured cache cannot be mounted or verified.
    ///
    /// This is the single mount-failure variant. It covers both an SSH call
    /// that never completed (a transport failure, whose `source` is `Some`) and
    /// a call that completed with a refusal or a mount that could not be
    /// verified (`source` is `None`). Either way the cache is not usable, so
    /// the run stops before the sync that follows.
    #[error("failed to mount the configured cache volume: {message}")]
    CacheMount {
        /// Human-readable description of the failure.
        message: String,
        /// Underlying synchronization error, when the SSH call itself failed.
        #[source]
        source: Option<SyncError>,
    },
    /// Raised when the cache could not be verified as unmounted.
    ///
    /// The server may still have been destroyed by the power-off fallback, but
    /// the guest's writes are not proven flushed, so the run does not report
    /// success. When the provider teardown also failed, `stage` names the stage
    /// that failed and `source` preserves the provider error for callers that
    /// inspect the error rather than its text.
    #[error(
        "the cache may not have been unmounted cleanly{stage}: {message}{status}",
        stage = teardown_stage_note(stage.as_ref()),
        status = teardown_status_note(completed.as_deref())
    )]
    Unmount {
        /// Description of the unmount failure, including a provider failure
        /// that followed it.
        message: String,
        /// Provider teardown failure that followed the unmount failure, if any.
        #[source]
        source: Option<Box<BackendError>>,
        /// Stage at which the provider teardown also failed, when reported.
        stage: Option<crate::volume::TeardownStage>,
        /// The completed workload, when the failure followed successful work.
        ///
        /// `None` when no workload completed; a caller wraps its own completed
        /// observation here so the remote exit status stays reportable.
        completed: Option<Box<ObservedRun>>,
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
    /// with a failure. The provider stage is carried too, so callers can tell a
    /// failed stop (the cache may still be attached) from a failed destroy
    /// (detachment has completed).
    #[error(
        "failed to destroy instance{stage}: {source}{status}",
        stage = teardown_stage_note(stage.as_ref()),
        status = teardown_status_note(completed.as_deref())
    )]
    Teardown {
        /// The completed workload, when the teardown followed successful work.
        ///
        /// `None` when a caller tears down an instance it never ran work on,
        /// as the benchmark's split lifecycle does. Boxed because the workload
        /// output is large and this error travels by value through the CLI.
        completed: Option<Box<ObservedRun>>,
        /// Stage at which the provider teardown failed, when reported.
        stage: Option<crate::volume::TeardownStage>,
        /// Provider-specific teardown error.
        #[source]
        source: BackendError,
    },
}

impl<BackendError> RunError<BackendError>
where
    BackendError: std::error::Error + 'static,
{
    /// Returns the workload that completed before a cleanup failure.
    ///
    /// For example, a run whose remote command exited 7 and whose teardown or
    /// guest unmount then failed returns that completed run here.
    ///
    /// # Returns
    ///
    /// The completed workload, or `None` when the failure was not a teardown
    /// or unmount failure or no workload value was available.
    #[must_use]
    pub const fn completed_run(&self) -> Option<&ObservedRun> {
        match self {
            Self::Teardown {
                completed: Some(run),
                ..
            }
            | Self::Unmount {
                completed: Some(run),
                ..
            } => Some(run),
            _ => None,
        }
    }

    /// Returns the remote exit status preserved through a cleanup failure.
    ///
    /// For example, exit status 7 is returned even though the CLI exits 1
    /// because teardown or the guest unmount failed.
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
}

/// Describes the provider stage a teardown failed at, when one was reported.
///
/// The stage separates a failed stop, where the cache may still be attached,
/// from a failed destroy, where detachment has already completed.
fn teardown_stage_note(stage: Option<&crate::volume::TeardownStage>) -> String {
    stage.map_or_else(String::new, |reported| {
        format!(" while {}", reported.as_str())
    })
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
