//! Errors and structured cleanup reporting for the run workflow.
//!
//! Kept apart from the orchestrator so the failure vocabulary is reviewable in
//! one place. A cleanup failure must not hide the failure that triggered it,
//! nor the remote command's own status, so the types here keep all three parts
//! — primary error, completed remote output, and typed cleanup failure with
//! residual resource identifiers — for the CLI to print together.

use thiserror::Error;

mod accessors;
mod manifest_note;
mod warning;

use super::ObservedRun;
pub use super::cancel_error::RunCancellation;
use crate::{
    readiness::AccessReadinessFailure,
    sync::{RemoteCommandOutput, SyncError},
};

mod cleanup_failure;
pub use cleanup_failure::RunCleanupFailure;
pub use warning::RunWarning;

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
    /// Raised when an exact transfer would reach the mounted cache volume.
    ///
    /// An exact transfer deletes entries the source does not contain, so a
    /// destination overlapping the cache mount would prune the retained
    /// cache. The check runs before the mount and the transfer, so a rejected
    /// destination leaves the cache intact.
    #[error("invalid destination: {message}")]
    InvalidDestination {
        /// Which destination overlaps the cache or could not be resolved.
        message: String,
    },
    /// Raised when a request's declared expiry cannot be resolved to a
    /// deadline.
    ///
    /// A clock or representation failure keeps the run fail-closed, but is
    /// reported and recorded as a failure rather than disguised as an expiry.
    #[error("request deadline could not be resolved: {message}")]
    DeadlineUnresolved {
        /// Why the expiry could not be resolved.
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

/// The manifest-safe reason a guest wrapper could not run the workload.
pub(crate) const WRAPPER_FAILED_REASON: &str =
    "the guest deadline wrapper could not run the workload";

/// The fixed category a manifest records when a request deadline could not be
/// resolved.
pub(crate) const DEADLINE_UNRESOLVED_MANIFEST_MESSAGE: &str =
    "request deadline could not be resolved";

/// The manifest-safe note that an instance may still exist after a failed
/// teardown.
pub(crate) const TEARDOWN_FAILED_NOTE: &str = "the instance may still exist";

pub(crate) use manifest_note::sync_problem;

/// Successful run result, including notes the CLI prints on standard error.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RunOutcome {
    /// Output of the remote command.
    pub output: RemoteCommandOutput,
    /// Non-fatal notes, such as a cache volume that could not be unmounted.
    pub warnings: Vec<RunWarning>,
}

#[cfg(test)]
#[path = "composition_tests.rs"]
mod composition_tests;

#[cfg(test)]
#[path = "../error_tests.rs"]
mod tests;
