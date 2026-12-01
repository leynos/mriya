//! Classification of a completed cache-mount SSH call.
//!
//! The SSH client reserves exit status 255 for its own failures. The remote
//! mount payload rewrites a remote 255 to 1, so a 255 or an absent status on
//! the completed call means SSH itself failed and the mount's state is
//! unknown. Every other non-zero status belongs to the mount command and is
//! tolerated. This module is the one place that rule is applied, and it also
//! owns the wording of the tolerated failure's report.

use std::fmt;

use crate::sync::{RemoteCommandOutput, SyncError};

/// Exit status the SSH client reserves for its own failures.
const SSH_TRANSPORT_FAILURE: i32 = 255;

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
    /// SSH itself failed, so the remote mount's result is unknown.
    Transport {
        /// Remote user the SSH call authenticated as.
        user: String,
        /// Host the SSH call targeted.
        host: String,
        /// Port the SSH call targeted.
        port: u16,
        /// Exit status reported by SSH: 255, or none when it had no status.
        status: Option<i32>,
        /// Trimmed stderr from the SSH call.
        stderr: String,
    },
    /// The mount command could not be run.
    Command(SyncError),
}

impl fmt::Display for MountFailure {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Transport {
                user,
                host,
                port,
                status,
                stderr,
            } => {
                let status_text = status.map_or_else(
                    || String::from("no exit status"),
                    |code| format!("status {code}"),
                );
                let stderr_text = if stderr.is_empty() {
                    "no stderr"
                } else {
                    stderr.as_str()
                };
                write!(
                    formatter,
                    "SSH failed while mounting the cache volume as {user}@{host}:{port} \
                     ({status_text}): {stderr_text}"
                )
            }
            Self::Command(err) => write!(formatter, "{err}"),
        }
    }
}

/// Classifies a completed mount call against the SSH status contract.
///
/// For example, status 0 is a mount, status 32 is a tolerated mount failure,
/// and status 255 or no status is a transport failure carrying the SSH
/// identity for the diagnostic.
pub(super) fn classify_mount_output(
    output: &RemoteCommandOutput,
    user: &str,
    host: &str,
    port: u16,
) -> Result<MountOutcome, MountFailure> {
    let stderr = output.stderr.trim().to_owned();
    match output.exit_code {
        Some(0) => Ok(MountOutcome::Mounted),
        Some(status) if status != SSH_TRANSPORT_FAILURE => {
            Ok(MountOutcome::BestEffortFailure { status, stderr })
        }
        status => Err(MountFailure::Transport {
            user: user.to_owned(),
            host: host.to_owned(),
            port,
            status,
            stderr,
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
    //! Classification cases for the SSH status contract.

    use rstest::rstest;

    use super::*;

    /// The classification a case expects.
    enum Expected {
        Mounted,
        Tolerated(i32),
        Transport(Option<i32>),
    }

    /// A completed call is judged by its status, not by how it was produced.
    #[rstest]
    #[case::mounted(Some(0), Expected::Mounted)]
    #[case::tolerated(Some(32), Expected::Tolerated(32))]
    #[case::ssh_reserved(Some(255), Expected::Transport(Some(255)))]
    #[case::no_status(None, Expected::Transport(None))]
    fn classifies_a_completed_mount(#[case] exit_code: Option<i32>, #[case] expected: Expected) {
        let output = RemoteCommandOutput {
            exit_code,
            stdout: String::new(),
            stderr: String::from("boom\n"),
        };

        let result = classify_mount_output(&output, "ubuntu", "203.0.113.7", 2222);

        match (result, expected) {
            (Ok(MountOutcome::Mounted), Expected::Mounted) => {}
            (
                Ok(MountOutcome::BestEffortFailure { status, stderr }),
                Expected::Tolerated(expected_status),
            ) => {
                assert_eq!(status, expected_status);
                assert_eq!(stderr, "boom");
            }
            (
                Err(MountFailure::Transport {
                    user,
                    host,
                    port,
                    status,
                    stderr,
                }),
                Expected::Transport(expected_status),
            ) => {
                assert_eq!(user, "ubuntu");
                assert_eq!(host, "203.0.113.7");
                assert_eq!(port, 2222);
                assert_eq!(status, expected_status);
                assert_eq!(stderr, "boom");
            }
            (other, _) => panic!("unexpected classification: {other:?}"),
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
