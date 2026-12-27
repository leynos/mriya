//! Shared run workflow types.

use super::error::RunError;
use crate::{
    backend::InstanceRequest,
    cancel::Cancellation,
    cleanup::{CleanupFailure, CleanupReport},
    ownership::ResourceLedger,
    sync::{RemoteCommandOutput, WorkspaceSource},
};

/// Why the step sequence stopped short of a completed remote command.
pub enum StepFailure<BackendError>
where
    BackendError: std::error::Error + 'static,
{
    /// A step failed before any signal arrived; cleanup still runs.
    Error(RunError<BackendError>),
    /// A signal interrupted a step or arrived between steps.
    Cancelled,
    /// A step failed while cancellation was already active.
    ///
    /// Classified when the step fails, before teardown starts, so a signal
    /// that arrives only during cleanup cannot reclassify an earlier failure
    /// as a cancellation.
    CancelledWithPrimary(RunError<BackendError>),
}

impl<BackendError> StepFailure<BackendError>
where
    BackendError: std::error::Error + 'static,
{
    /// Records whether cancellation was active when this failure occurred.
    ///
    /// Call this before teardown starts: a signal arriving during cleanup
    /// must not change how a failure from the finished step is reported.
    pub(super) fn classify(self, cancellation: &Cancellation) -> Self {
        match self {
            Self::Error(error) if cancellation.is_cancelled() => Self::CancelledWithPrimary(error),
            other => other,
        }
    }
}

/// How ownership-aware cleanup ended.
pub enum CleanupOutcome {
    /// Cleanup verified every postcondition.
    Completed(CleanupReport),
    /// Cleanup ran but could not verify its postconditions.
    Failed(CleanupFailure),
    /// A second signal stopped cleanup before it finished.
    Interrupted,
}

/// Which phase a sync-layer failure came from.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum HookContext {
    /// Workspace synchronization.
    Sync,
    /// Cloud-init readiness polling.
    Provisioning,
    /// Workload or hook remote execution.
    Remote,
}

/// Inputs shared by every step of one run.
#[derive(Clone, Copy)]
pub struct RunInputs<'a> {
    /// The request that describes the instance to provision.
    pub request: &'a InstanceRequest,
    /// The run's ownership ledger.
    pub ledger: &'a ResourceLedger,
    /// Domain-neutral reference to the workspace to synchronize.
    pub source: WorkspaceSource<'a>,
    /// Command to execute on the remote host.
    pub remote_command: &'a str,
    /// Cancellation view shared with the signal listener.
    pub cancellation: &'a Cancellation,
}

/// The result of a run that also ran the optional benchmark probes.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ObservedRun {
    /// The workload's own output, exactly as
    /// [`RunOrchestrator::execute`](crate::run::RunOrchestrator::execute)
    /// returns it.
    pub output: RemoteCommandOutput,
    /// Standard output of the pre-workload hook, when one was configured.
    pub pre_stdout: Option<String>,
    /// Standard output of the post-workload hook, when one was configured.
    pub post_stdout: Option<String>,
}
