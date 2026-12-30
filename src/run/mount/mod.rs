//! Cache volume mounting and its phase observation.
//!
//! A mount is best-effort: a volume that lacks a filesystem or refuses to mount
//! must not fail an otherwise usable run. The SSH call itself is not
//! best-effort, though: if it did not complete, the mount's state is unknown
//! and the connection cannot be trusted for the sync that follows.
//!
//! The status contract a completed call is judged against belongs to the sync
//! adapter, which classifies the call and hands back a typed outcome.
//! [`classification`] only observes that outcome and words the tolerated
//! failure's report.

mod classification;

use std::fmt;

use classification::{MountFailure, MountOutcome, observe};

use super::{RunError, RunOrchestrator};
use crate::{
    backend::{Backend, InstanceNetworking, InstanceRequest},
    bench::{observe::Observation, record::PhaseKind},
    run_control::RunControl,
    sync::CommandRunner,
    volume::VolumeBackend,
};

impl<B, R> RunOrchestrator<B, R>
where
    B: Backend + VolumeBackend,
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
    /// through the runner. A call that could not be made reports
    /// [`RunError::Mount`], not a sync failure, because the mount is not part
    /// of the workspace transfer. A transport failure is reported separately,
    /// because the mount's result is unknown and the same SSH break would
    /// corrupt the sync that follows. When a stop reason was recorded before or
    /// after the call, [`RunError::Stopped`] takes precedence over the mount
    /// or transport diagnostic so the run exits with 130, 143, or 124 while the
    /// diagnostic stays in the message.
    pub(super) fn mount_volume_if_needed(
        &self,
        networking: &InstanceNetworking,
        request: &InstanceRequest,
    ) -> Result<(), RunError<B::Error>> {
        if request.volume_id.is_none() {
            return Ok(());
        }

        let mounted = self.observe_cache_restore(|| self.mount_cache(networking));
        match mounted {
            Ok(()) => Ok(()),
            Err(failure) => Err(self.mount_failure(failure)),
        }
    }

    /// Converts a mount failure into the run error vocabulary.
    fn mount_failure(&self, failure: MountFailure) -> RunError<B::Error> {
        let observed_reason = failure
            .stop_reason()
            .or_else(|| self.control.as_ref().and_then(RunControl::poll_stop));
        match failure {
            MountFailure::Command(source) => {
                let message = source.to_string();
                if let Some(reason) = observed_reason {
                    return RunError::Stopped { reason, message };
                }
                RunError::Mount { message, source }
            }
            other @ MountFailure::Transport { .. } => {
                let message = other.to_string();
                if let Some(reason) = observed_reason {
                    return RunError::Stopped { reason, message };
                }
                RunError::CacheMount { message }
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
                let reason = classification::best_effort_mount_reason(*status, stderr);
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
        let result = self.control.as_ref().map_or_else(
            || self.syncer.mount_cache(networking, self.env.as_ref()),
            |control| {
                self.syncer
                    .mount_cache_controlled(networking, self.env.as_ref(), control)
            },
        );
        result.map_err(MountFailure::Command).and_then(observe)
    }
}
