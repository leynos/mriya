//! Errors and structured cleanup reporting for the run workflow.
//!
//! Kept apart from the orchestrator so the failure vocabulary is reviewable in
//! one place. A cleanup failure must not hide the failure that triggered it,
//! nor the remote command's own status, so the types here keep all three parts
//! — primary error, completed remote output, and typed cleanup failure with
//! residual resource identifiers — for the CLI to print together.

use std::fmt;

use camino::Utf8PathBuf;
use thiserror::Error;

use super::ObservedRun;
pub use super::cancel_error::RunCancellation;
use crate::{
    cancel::Signal,
    cleanup::CleanupFailure,
    readiness::AccessReadinessFailure,
    sync::{RemoteCommandOutput, SyncError},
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
    /// Raised when teardown fails after the workload completed.
    ///
    /// The workload's own result is carried so the caller can report the
    /// remote exit status even though the process still exits with a failure.
    /// The source is boxed because the failure may come either from the
    /// provider's destroy call or from ownership-aware cleanup, which reports
    /// a [`CleanupFailure`] rather than a backend error.
    #[error(
        "failed to destroy instance: {source}{status}{notes}",
        status = teardown_status_note(completed.as_deref()),
        notes = teardown_warnings_note(warnings)
    )]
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
        warnings: Vec<String>,
    },
    /// Raised when ownership-aware cleanup cannot verify its postconditions.
    ///
    /// The wrapper is its own source, so a chain walker reaches the typed
    /// [`CleanupFailure`] rather than stopping at the outer error. `Display`
    /// is the wrapper's message, which already renders the primary error.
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

/// Everything known when cleanup could not verify its postconditions.
#[derive(Debug)]
pub struct RunCleanupFailure<BackendError>
where
    BackendError: std::error::Error + 'static,
{
    /// The failure that triggered cleanup, when there was one.
    pub primary: Option<Box<RunError<BackendError>>>,
    /// Output of a remote command that completed before cleanup ran.
    pub output: Option<RemoteCommandOutput>,
    /// Typed cleanup failure, absent when a second signal interrupted cleanup.
    pub cleanup: Option<CleanupFailure>,
    /// Whether cleanup verified every postcondition.
    ///
    /// A failure that merely carries notes — a signal during cleanup, or a
    /// journal that could not be removed — has verified cleanup, and the
    /// message must not call it incomplete.
    pub cleanup_verified: bool,
    /// Journal that `mriya recover` can replay.
    pub journal: Option<Utf8PathBuf>,
    /// Whether a second signal stopped cleanup early.
    pub interrupted: bool,
    /// A signal that arrived while cleanup was running.
    pub signal: Option<Signal>,
    /// Non-fatal notes gathered before and during cleanup.
    pub warnings: Vec<String>,
}

impl<BackendError> RunCleanupFailure<BackendError>
where
    BackendError: std::error::Error + 'static,
{
    /// Describes the cleanup part of the failure.
    fn cleanup_message(&self) -> String {
        if self.interrupted {
            return String::from(
                "cleanup was interrupted by a second signal; run `mriya recover` to finish it",
            );
        }
        if let Some(error) = self.cleanup.as_ref() {
            return format!("cleanup failed: {error}");
        }
        if self.cleanup_verified {
            return String::from("cleanup verified every postcondition");
        }
        String::from("cleanup did not complete")
    }

    /// Describes the remote command's status, when one ran.
    fn output_message(&self) -> Option<String> {
        self.output.as_ref().map(|output| {
            output.exit_code.map_or_else(
                || String::from("remote command terminated without an exit status"),
                |code| format!("remote command exited with status {code}"),
            )
        })
    }
}

impl<BackendError> fmt::Display for RunCleanupFailure<BackendError>
where
    BackendError: std::error::Error + 'static,
{
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut parts = Vec::new();
        if let (true, Some(primary)) = (self.cleanup_verified, self.primary.as_deref()) {
            parts.push(primary.to_string());
            parts.push(self.cleanup_message());
        } else {
            parts.push(self.cleanup_message());
            if let Some(primary) = self.primary.as_deref() {
                parts.push(format!("after: {primary}"));
            }
        }
        if let Some(output) = self.output_message() {
            parts.push(output);
        }
        if let Some(journal) = self.journal.as_ref() {
            parts.push(format!("journal: {journal}"));
        }
        if let Some(signal) = self.signal {
            parts.push(format!("{} arrived during cleanup", signal.as_str()));
        }
        formatter.write_str(&parts.join("; "))?;
        for warning in &self.warnings {
            write!(formatter, "; note: {warning}")?;
        }
        Ok(())
    }
}

impl<BackendError> std::error::Error for RunCleanupFailure<BackendError>
where
    BackendError: std::error::Error + 'static,
{
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        self.cleanup
            .as_ref()
            .map(|error| error as &(dyn std::error::Error + 'static))
    }
}

/// Successful run result, including notes the CLI prints on standard error.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RunOutcome {
    /// Output of the remote command.
    pub output: RemoteCommandOutput,
    /// Non-fatal notes, such as a cache volume that could not be unmounted.
    pub warnings: Vec<String>,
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

/// Renders the non-fatal notes gathered before teardown failed.
///
/// The notes are appended rather than dropped so a cache volume that could not
/// be unmounted, or a journal that could not be removed, still reaches the
/// operator beside the teardown failure.
fn teardown_warnings_note(warnings: &[String]) -> String {
    warnings.iter().fold(String::new(), |mut note, warning| {
        note.push_str("; note: ");
        note.push_str(warning);
        note
    })
}

#[cfg(test)]
mod tests {
    //! Unit tests for composing the structured failure messages.

    use rstest::rstest;

    use super::*;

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
            journal: Some(Utf8PathBuf::from("/var/state/mriya/runs/a.json")),
            interrupted: false,
            signal: None,
            warnings: Vec::new(),
        };
        let rendered = failure.to_string();
        assert!(
            rendered.contains("cleanup failed: backend said no"),
            "{rendered}"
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
            rendered.contains("/var/state/mriya/runs/a.json"),
            "{rendered}"
        );
    }

    #[rstest]
    fn an_interrupted_cleanup_names_recover() {
        let failure: RunCleanupFailure<Backend> = RunCleanupFailure {
            primary: None,
            output: None,
            cleanup: None,
            cleanup_verified: false,
            journal: Some(Utf8PathBuf::from("/tmp/journal.json")),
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
            journal: None,
            interrupted: false,
            signal: None,
            warnings: vec![String::from("preserved volume vol-1")],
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
