//! What the run layer observes from a completed cache-mount call.
//!
//! The SSH status contract, including the reserved 255 and the payload's
//! rewrite of a remote 255 to 1, belongs to the sync adapter. This module only
//! translates the adapter's typed outcome into the run layer's observation and
//! owns the wording of the tolerated failure's report.

use std::fmt;

use crate::{
    run_control::StopReason,
    sync::{CacheMountOutcome, SyncError},
};

/// The result of a mount attempt whose SSH call completed.
#[derive(Debug)]
pub(super) enum MountOutcome {
    /// The volume is mounted, including when it already was.
    Mounted,
    /// The mount failed, which a run tolerates.
    BestEffortFailure {
        /// Status reported by the remote mount.
        status: i32,
        /// Trimmed stderr reported by the remote mount.
        stderr: String,
    },
}

/// Why the cache mount did not settle the volume's state.
#[derive(Debug)]
pub(super) enum MountFailure {
    /// SSH itself failed, so the remote mount's result is unknown. The
    /// adapter's diagnostic is carried as domain text.
    Transport {
        /// Diagnostic rendered by the sync adapter.
        message: String,
    },
    /// The mount command could not be run.
    Command(SyncError),
}

impl fmt::Display for MountFailure {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Transport { message } => write!(formatter, "{message}"),
            Self::Command(err) => write!(formatter, "{err}"),
        }
    }
}

impl MountFailure {
    /// Returns the stop reason when the mount failed because the run stopped.
    pub(super) const fn stop_reason(&self) -> Option<StopReason> {
        match self {
            Self::Command(SyncError::Cancelled { reason, .. }) => Some(*reason),
            Self::Command(_) | Self::Transport { .. } => None,
        }
    }
}

/// Translates the adapter's typed outcome into the run layer's observation.
///
/// For example, a mounted volume becomes [`MountOutcome::Mounted`], a tolerated
/// mount failure keeps its status and stderr, and a transport failure becomes
/// [`MountFailure::Transport`].
pub(super) fn observe(outcome: CacheMountOutcome) -> Result<MountOutcome, MountFailure> {
    match outcome {
        CacheMountOutcome::Mounted => Ok(MountOutcome::Mounted),
        CacheMountOutcome::TolerableFailure { status, stderr } => {
            Ok(MountOutcome::BestEffortFailure { status, stderr })
        }
        CacheMountOutcome::TransportFailure(failure) => Err(MountFailure::Transport {
            message: failure.to_string(),
        }),
    }
}

/// Describes a mount failure the run tolerates.
///
/// The text is what an observer receives as the unverified phase's reason, so
/// it carries the status and any stderr rather than a bare "mount failed".
pub(super) fn best_effort_mount_reason(status: i32, stderr: &str) -> String {
    if stderr.is_empty() {
        format!("cache mount exited with status {status}")
    } else {
        format!("cache mount exited with status {status}: {stderr}")
    }
}

#[cfg(test)]
mod tests {
    //! The run layer's observation of the adapter's typed outcomes.

    use super::*;

    /// A tolerated failure keeps its status and stderr for the observer.
    #[test]
    fn a_tolerated_failure_is_observed_with_its_details() {
        let outcome = observe(CacheMountOutcome::TolerableFailure {
            status: 32,
            stderr: String::from("wrong fs type"),
        })
        .expect("a tolerated failure is not an error");

        match outcome {
            MountOutcome::BestEffortFailure { status, stderr } => {
                assert_eq!(status, 32);
                assert_eq!(stderr, "wrong fs type");
            }
            other @ MountOutcome::Mounted => panic!("unexpected outcome: {other:?}"),
        }
    }

    /// The tolerated failure's reason carries the status and trimmed stderr.
    #[test]
    fn the_reason_carries_the_status_and_stderr() {
        assert_eq!(
            best_effort_mount_reason(32, "wrong fs type"),
            "cache mount exited with status 32: wrong fs type"
        );
        assert_eq!(
            best_effort_mount_reason(32, ""),
            "cache mount exited with status 32"
        );
    }
}
