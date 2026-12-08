//! Cache-volume mounting and its observation.

use std::time::{Duration, Instant};

use super::{RunError, RunOrchestrator, TeardownTarget, VolumePhase};
use crate::{
    backend::{Backend, InstanceNetworking},
    bench::{observe::Observation, record::PhaseKind},
    run::RunRecorder,
    sync::{CommandRunner, SyncError},
};

/// What a completed cache mount settled.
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
    Transport(String),
    /// The mount call could not run.
    Command(SyncError),
}

impl<B, R> RunOrchestrator<B, R>
where
    B: Backend + crate::volume::VolumeBackend,
    B::Error: std::fmt::Display + Send + Sync + std::error::Error + 'static,
    R: CommandRunner,
{
    /// Mounts the cache volume only when the request attached one.
    ///
    /// For example, a request carrying a `volume_id` mounts it, while one
    /// without an attached volume returns `Ok(())` without contacting the
    /// instance at all.
    pub(in crate::run) async fn mount_volume_if_needed(
        &self,
        phase: &VolumePhase<'_>,
        recorder: Option<&mut RunRecorder<'_>>,
    ) -> Result<(), RunError<B::Error>> {
        if phase.request.volume_id.is_none() {
            return Ok(());
        }
        self.observer
            .observe(crate::bench::observe::Observation::PhaseStarted(
                PhaseKind::CacheRestore,
            ));
        let started = Instant::now();
        let mounted = self.mount_cache_outcome(phase.networking);
        let duration = started.elapsed();
        self.observe_mount(&mounted, duration);
        match mounted {
            Ok(_) => Ok(()),
            Err(MountFailure::Command(err)) => {
                let message = self
                    .destroy_with_note(
                        &TeardownTarget::new(phase.handle, phase.request.volume_id.as_deref()),
                        &err,
                        recorder,
                    )
                    .await;
                Err(RunError::Sync {
                    message,
                    source: err,
                })
            }
            Err(MountFailure::Transport(message)) => {
                let cleaned = self
                    .destroy_with_note(
                        &TeardownTarget::new(phase.handle, phase.request.volume_id.as_deref()),
                        &message,
                        recorder,
                    )
                    .await;
                Err(RunError::CacheMount { message: cleaned })
            }
        }
    }

    /// Records the `CacheRestore` observation for a mount outcome.
    ///
    /// A tolerated mount failure is reported as unverified with its status and
    /// stderr, so neither the manifest nor the benchmark observer presents it
    /// as a clean mount.
    fn observe_mount(&self, mounted: &Result<MountOutcome, MountFailure>, duration: Duration) {
        match mounted {
            Ok(MountOutcome::Mounted) => {
                self.observer.observe(Observation::PhaseFinished {
                    phase: PhaseKind::CacheRestore,
                    duration,
                    succeeded: true,
                });
            }
            Ok(MountOutcome::BestEffortFailure { status, stderr }) => {
                let reason = if stderr.is_empty() {
                    format!("cache mount exited with status {status}")
                } else {
                    format!("cache mount exited with status {status}: {stderr}")
                };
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
    }

    /// Mounts the cache volume via SSH and classifies the completed call.
    fn mount_cache_outcome(
        &self,
        networking: &InstanceNetworking,
    ) -> Result<MountOutcome, MountFailure> {
        match self.syncer.mount_cache(networking, self.env.as_ref()) {
            Ok(crate::sync::CacheMountOutcome::Mounted) => Ok(MountOutcome::Mounted),
            Ok(crate::sync::CacheMountOutcome::TolerableFailure { status, stderr }) => {
                Ok(MountOutcome::BestEffortFailure { status, stderr })
            }
            Ok(crate::sync::CacheMountOutcome::TransportFailure(failure)) => {
                Err(MountFailure::Transport(failure.to_string()))
            }
            Err(err) => Err(MountFailure::Command(err)),
        }
    }
}
