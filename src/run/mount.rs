//! Cache volume mounting and classification of its SSH result.
//!
//! A mount is best-effort: a volume that lacks a filesystem or refuses to mount
//! must not fail an otherwise usable run. The SSH call itself is not
//! best-effort, though: if it did not complete, the mount's state is unknown
//! and the connection cannot be trusted for the sync that follows.

use std::fmt;

use super::{RunError, RunOrchestrator};
use crate::{
    backend::{Backend, InstanceHandle, InstanceNetworking, InstanceRequest},
    bench::{observe::Observation, record::PhaseKind},
    sync::{CommandRunner, SyncError, mount_cache_command},
};

/// Exit status the SSH client reserves for its own failures.
///
/// The remote mount payload maps a remote 255 to 1, so seeing this status on
/// the completed call means SSH itself failed rather than the mount.
const SSH_TRANSPORT_FAILURE: i32 = 255;

/// The result of a mount attempt whose SSH call completed.
enum MountOutcome {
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
enum MountFailure {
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

impl<B, R> RunOrchestrator<B, R>
where
    B: Backend,
    B::Error: fmt::Display + Send + Sync + std::error::Error + 'static,
    R: CommandRunner,
{
    /// Mounts the cache volume only when the request attached one.
    ///
    /// For example, a request carrying a `volume_id` mounts it, while one
    /// without an attached volume returns `Ok(())` without contacting the
    /// instance at all.
    ///
    /// A mount that ran and failed is tolerated: the run continues, the phase
    /// is reported as unverified, and the remote stderr reaches the operator
    /// through the runner. A transport failure is not tolerated, because the
    /// mount's result is unknown and the same SSH break would corrupt the sync
    /// that follows.
    pub(super) async fn mount_volume_if_needed(
        &self,
        handle: &InstanceHandle,
        networking: &InstanceNetworking,
        request: &InstanceRequest,
    ) -> Result<(), RunError<B::Error>> {
        if request.volume_id.is_none() {
            return Ok(());
        }

        // The observation ends before failure cleanup starts, so teardown is
        // not attributed to the cache-restore phase.
        let mounted = self.observe_cache_restore(|| self.mount_cache(networking));
        match mounted {
            Ok(()) => Ok(()),
            Err(MountFailure::Command(err)) => {
                let message = self.destroy_with_note(handle, &err).await;
                Err(RunError::Sync {
                    message,
                    source: err,
                })
            }
            Err(transport @ MountFailure::Transport { .. }) => {
                let message = self.destroy_with_note(handle, &transport).await;
                Err(RunError::CacheMount { message })
            }
        }
    }

    /// Times the cache mount and reports its outcome.
    ///
    /// A tolerated mount failure is reported as an unverified phase rather than
    /// a successful one: the cache was not restored, and a benchmark must not
    /// record it as if it had been. The failure's status and stderr form the
    /// reason, so an observer can surface them without a logging framework.
    fn observe_cache_restore(
        &self,
        work: impl FnOnce() -> Result<MountOutcome, MountFailure>,
    ) -> Result<(), MountFailure> {
        self.observer
            .observe(Observation::PhaseStarted(PhaseKind::CacheRestore));
        let started = std::time::Instant::now();
        let result = work();
        let duration = started.elapsed();

        match &result {
            Ok(MountOutcome::Mounted) => {
                self.observer.observe(Observation::PhaseFinished {
                    phase: PhaseKind::CacheRestore,
                    duration,
                    succeeded: true,
                });
            }
            Ok(MountOutcome::BestEffortFailure { status, stderr }) => {
                let reason = best_effort_mount_reason(*status, stderr);
                self.observer.observe(Observation::PhaseUnverified {
                    phase: PhaseKind::CacheRestore,
                    duration,
                    reason: &reason,
                });
            }
            Err(_) => {
                self.observer.observe(Observation::PhaseFinished {
                    phase: PhaseKind::CacheRestore,
                    duration,
                    succeeded: false,
                });
            }
        }

        result.map(|_| ())
    }

    /// Mounts the cache volume via SSH and creates cache subdirectories.
    ///
    /// The mount command is idempotent and reports the volume's final state: it
    /// succeeds when the path is already a mount point, and otherwise creates
    /// the directory and mounts `/dev/vdb`, then checks the path again so a
    /// concurrent mount still counts as success. A remaining failure status is
    /// reported unchanged, except that a remote 255 is mapped to 1 so SSH's
    /// reserved status stays unambiguous.
    ///
    /// When `create_cache_directories` is enabled in the sync configuration,
    /// the cache subdirectories are created on either successful path,
    /// including an already-mounted volume, so that language toolchains can
    /// write immediately. Creation is only *attempted*, never guaranteed: the
    /// creation command ends in `2>/dev/null || true`, so a read-only or full
    /// filesystem leaves no directories without failing anything.
    ///
    /// For example, a mount that exits 32 without the path becoming a mount
    /// point reports a best-effort failure so the run can continue, while a
    /// status of 255 or an absent status reports a transport failure because
    /// SSH itself did not complete the call.
    fn mount_cache(&self, networking: &InstanceNetworking) -> Result<MountOutcome, MountFailure> {
        let config = self.syncer.config();
        let output = self
            .syncer
            .run_remote_raw(networking, &mount_cache_command(config))
            .map_err(MountFailure::Command)?;

        match output.exit_code {
            Some(0) => Ok(MountOutcome::Mounted),
            Some(status) if status != SSH_TRANSPORT_FAILURE => {
                Ok(MountOutcome::BestEffortFailure {
                    status,
                    stderr: output.stderr.trim().to_owned(),
                })
            }
            status => Err(MountFailure::Transport {
                user: config.ssh_user.clone(),
                host: networking.public_ip.to_string(),
                port: networking.ssh_port,
                status,
                stderr: output.stderr.trim().to_owned(),
            }),
        }
    }
}

/// Describes a mount failure the run tolerates.
///
/// The text is what an observer receives as the unverified phase's reason, so
/// it carries the status and any stderr rather than a bare "mount failed".
fn best_effort_mount_reason(status: i32, stderr: &str) -> String {
    if stderr.is_empty() {
        format!("cache mount exited with status {status}")
    } else {
        format!("cache mount exited with status {status}: {stderr}")
    }
}
