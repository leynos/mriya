//! Accessors and manifest-safe rendering for run failures.

use std::fmt::Display;

use super::{
    DEADLINE_UNRESOLVED_MANIFEST_MESSAGE,
    RunError,
    manifest_note::{sync_problem, teardown_manifest_message, without_teardown_note},
};
use crate::{
    provenance::RunStatus,
    run::ObservedRun,
    sync::SyncError,
    teardown::append_teardown_note,
};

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
            Self::Cancelled(cancelled) => cancelled
                .cleanup
                .as_deref()
                .and_then(|failure| failure.output.as_ref())
                .and_then(|output| output.exit_code),
            _ => None,
        }
    }

    /// Returns the manifest status this error records.
    ///
    /// A stop has its own status so a reader can tell an operator interrupt
    /// from a remote failure that happened to arrive at the same time.
    #[must_use]
    pub fn status(&self) -> RunStatus {
        match self {
            Self::Interrupted { .. } | Self::Cancelled(_) => RunStatus::Interrupted,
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
            Self::Cleanup { failure } => failure
                .primary
                .as_deref()
                .map_or(RunStatus::Failed, Self::status),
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
            | Self::InvalidCompare { .. }
            | Self::InvalidDestination { .. }
            | Self::DeadlineUnresolved { .. } => RunStatus::Failed,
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
            // Every failure that `with_teardown_note` can reach keeps its
            // controlled text only: the manifest note already records that
            // teardown failed, so the appended provider diagnostic is dropped
            // rather than copied into the saved outcome.
            Self::BootstrapTimeout { message }
            | Self::WrapperFailed { message }
            | Self::InvalidCompare { message }
            | Self::InvalidDestination { message }
            | Self::Interrupted { message }
            | Self::Expired { message } => without_teardown_note(message),
            // A clock can return arbitrary text in its error, including a
            // credential, so the manifest records only the fixed category. The
            // operator's diagnostic keeps the clock's own detail.
            Self::DeadlineUnresolved { .. } => {
                without_teardown_note(DEADLINE_UNRESOLVED_MANIFEST_MESSAGE)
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
            Self::Cleanup { failure } => failure
                .primary
                .as_deref()
                .map_or_else(|| String::from("cleanup failed"), Self::manifest_message),
            Self::Cancelled(_) => String::from("run interrupted by a signal"),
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
            | Self::InvalidDestination { message }
            | Self::DeadlineUnresolved { message }
            | Self::Interrupted { message }
            | Self::Expired { message } => message.clone(),
            provision @ Self::Provision(_) => provision.to_string(),
            teardown @ Self::Teardown { .. } => teardown.to_string(),
            cleanup @ Self::Cleanup { .. } => cleanup.to_string(),
            cancelled @ Self::Cancelled(_) => cancelled.to_string(),
        }
    }

    /// Rebuilds this error with `message` as its diagnostic.
    ///
    /// A provisioning, teardown, cleanup or cancellation failure has no work
    /// message to replace and is returned unchanged.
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
            Self::InvalidDestination { .. } => Self::InvalidDestination { message },
            Self::DeadlineUnresolved { .. } => Self::DeadlineUnresolved { message },
            Self::Interrupted { .. } => Self::Interrupted { message },
            Self::Expired { .. } => Self::Expired { message },
            provision @ Self::Provision(_) => provision,
            teardown @ Self::Teardown { .. } => teardown,
            cleanup @ Self::Cleanup { .. } => cleanup,
            cancelled @ Self::Cancelled(_) => cancelled,
        }
    }
}
