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
use crate::{
    readiness::AccessReadinessFailure,
    ssh_access::SshAccessError,
    sync::{RemoteCommandOutput, SyncError},
};

/// A non-fatal warning gathered before or during a run.
///
/// Warnings carry typed data or an opaque diagnostic string from the backend.
/// The presentation layer renders the operator-facing wording.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum RunWarning {
    /// An allocation outcome is unknown; recovery must reconcile the tag.
    UnknownOutcome {
        /// Allocation tag recorded for the run.
        tag: String,
        /// Journal reference, when the ledger has a journal.
        journal: Option<crate::ownership::JournalRef>,
    },
    /// Removing the recovery journal failed.
    JournalRemovalFailed {
        /// Human-readable removal failure.
        message: String,
    },
    /// A preserved resource was detached and left in place.
    Preserved {
        /// Resource left detached.
        resource: crate::ownership::ResourceRef,
    },
    /// A warning reported by ownership-aware cleanup.
    Cleanup(String),
    /// The cache volume could not be released before cleanup.
    CacheRelease {
        /// Mount path the unmount targeted.
        mount_path: String,
        /// Why the release failed.
        detail: String,
    },
    /// A step failed while a signal was being handled.
    StepFailedDuringSignal {
        /// Rendered failure from the racing step.
        message: String,
    },
    /// Any other warning carried as text.
    Other(String),
}

impl From<String> for RunWarning {
    fn from(message: String) -> Self { Self::Other(message) }
}

impl From<&str> for RunWarning {
    fn from(message: &str) -> Self { Self::Other(message.to_owned()) }
}

mod cleanup_failure;
pub use cleanup_failure::RunCleanupFailure;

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
        match self {
            Self::Teardown {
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
}

/// Successful run result, including notes the CLI prints on standard error.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RunOutcome {
    /// Output of the remote command.
    pub output: RemoteCommandOutput,
    /// Non-fatal notes, such as a cache volume that could not be unmounted.
    pub warnings: Vec<RunWarning>,
}

#[cfg(test)]
mod tests {
    //! Unit tests for composing the structured failure messages.

    use rstest::rstest;

    use super::*;
    use crate::cleanup::CleanupFailure;

    #[derive(Debug, thiserror::Error)]
    #[error("backend said no")]
    struct Backend;

    fn output(code: Option<i32>) -> RemoteCommandOutput {
        RemoteCommandOutput {
            exit_code: code,
            stdout: String::new(),
            stderr: String::new(),
        }
    }

    #[rstest]
    fn cleanup_failure_renders_every_part() {
        let mut cleanup = CleanupFailure::new();
        cleanup.add_cause("backend said no");
        let failure: RunCleanupFailure<Backend> = RunCleanupFailure {
            primary: Some(Box::new(RunError::Provision(Backend))),
            output: Some(output(Some(7))),
            cleanup: Some(cleanup),
            cleanup_verified: false,
            recovery: Some(crate::ownership::RecoveryHint::journal_kept(
                crate::ownership::JournalRef::parse("/var/state/mriya/runs/a.json")
                    .expect("the test reference is non-blank"),
            )),
            interrupted: false,
            signal: None,
            warnings: Vec::new(),
        };
        let rendered = failure.to_string();
        assert!(
            rendered.starts_with("cleanup failed: backend said no"),
            "{rendered}"
        );
        assert!(
            !rendered.contains("cleanup failed: cleanup failed:"),
            "the cleanup failure prefix must appear once: {rendered}"
        );
        assert!(
            rendered.contains("after: failed to create instance"),
            "{rendered}"
        );
        assert!(
            rendered.contains("remote command exited with status 7"),
            "{rendered}"
        );
        assert!(
            rendered.contains(
                "run `mriya recover` to finish cleanup recorded in /var/state/mriya/runs/a.json"
            ),
            "a kept journal must carry the replay instruction: {rendered}"
        );
        assert!(
            rendered.contains("cleanup failed: backend said no"),
            "the primary error must survive the instruction: {rendered}"
        );
        assert!(
            rendered.contains("remote command exited with status 7"),
            "the completed output must survive the instruction: {rendered}"
        );
    }

    #[rstest]
    fn an_interrupted_cleanup_names_recover() {
        let failure: RunCleanupFailure<Backend> = RunCleanupFailure {
            primary: None,
            output: None,
            cleanup: None,
            cleanup_verified: false,
            recovery: Some(crate::ownership::RecoveryHint::journal_kept(
                crate::ownership::JournalRef::parse("/tmp/journal.json")
                    .expect("the test reference is non-blank"),
            )),
            interrupted: true,
            signal: None,
            warnings: Vec::new(),
        };

        let rendered = failure.to_string();
        assert!(rendered.contains("second signal"), "{rendered}");
        assert!(rendered.contains("mriya recover"), "{rendered}");
    }

    #[rstest]
    fn a_verified_cleanup_reads_as_success_of_that_step() {
        let failure: RunCleanupFailure<Backend> = RunCleanupFailure {
            primary: Some(Box::new(RunError::Provision(Backend))),
            output: None,
            cleanup: None,
            cleanup_verified: true,
            recovery: None,
            interrupted: false,
            signal: None,
            warnings: vec![RunWarning::Other(String::from("preserved volume vol-1"))],
        };

        let rendered = failure.to_string();
        assert!(
            rendered.contains(
                "failed to create instance: backend said no; cleanup verified every postcondition"
            ),
            "{rendered}"
        );
        assert!(
            rendered.contains("note: preserved volume vol-1"),
            "{rendered}"
        );
    }
}
