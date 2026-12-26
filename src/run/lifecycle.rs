//! The split between an attempt's work and its cleanup.
//!
//! A benchmark bounds the work and the cleanup by separate deadlines, so it
//! needs both halves as separate steps. The ordinary `execute_observed` path
//! keeps them together.
//!
//! A successful split execution returns a [`CleanupToken`] that binds the
//! instance to the cache volume that was attached to it and the guest path it
//! was mounted at. Teardown consumes the token, so a cached run cannot reach
//! the provider teardown without first attempting the guest unmount that
//! protects its writes.

use std::{fmt::Display, time::Instant};

use camino::Utf8Path;

use super::{
    ObservedRun,
    ProvisionedInstance,
    RunError,
    RunOrchestrator,
    RunPhase,
    StepContext,
    unmount::{UnmountTarget, record_unmount, unmount_cache_with},
};
use crate::{
    backend::{Backend, InstanceHandle, InstanceNetworking, InstanceRequest},
    bench::{observe::Observation, record::PhaseKind},
    sync::{CommandRunner, DeadlineCommandRunner, Syncer},
    teardown::append_teardown_note,
    volume::{TeardownFailure, VolumeBackend},
};

/// Ownership of a completed run's instance and cache cleanup.
///
/// Returned by [`RunOrchestrator::execute_phases`] once the workload has
/// finished. The token carries the instance and the volume identifier from the
/// request that created it, so a cached run cannot be torn down with the cache
/// left attached. Dropping a token without passing it to
/// [`RunOrchestrator::teardown_observed`] leaves the instance running.
#[derive(Debug)]
#[must_use = "the instance is still running until the token is passed to teardown_observed"]
pub struct CleanupToken {
    /// Instance that must be destroyed.
    pub(super) handle: InstanceHandle,
    /// Cache volume attached to the instance, when the request configured one.
    pub(super) volume_id: Option<String>,
    /// Connection details used to unmount the cache before deleting the server.
    pub(super) networking: InstanceNetworking,
    /// Guest path the cache was mounted at when this token was created.
    ///
    /// Captured from the syncer that performed the run so a separate cleanup
    /// orchestrator cannot unmount the wrong path.
    pub(super) mount_path: String,
}

impl CleanupToken {
    /// Returns the handle of the instance that still needs teardown.
    ///
    /// # Returns
    ///
    /// The provider identifier, zone and boot record of the running instance.
    #[must_use]
    pub const fn handle(&self) -> &InstanceHandle { &self.handle }

    /// Returns the cache volume that must be detached, if one is attached.
    ///
    /// # Returns
    ///
    /// `Some` with the identifier from the request that created the instance
    /// when a cache was configured, or `None` for a no-cache run.
    #[must_use]
    pub fn volume_id(&self) -> Option<&str> { self.volume_id.as_deref() }
}

impl<B, R> RunOrchestrator<B, R>
where
    B: Backend + VolumeBackend,
    B::Error: std::fmt::Display + Send + Sync + std::error::Error + 'static,
    R: CommandRunner,
{
    /// Runs every phase up to the post-workload probe and returns the cleanup
    /// token with the observations.
    ///
    /// The instance is not destroyed and the cache is not unmounted, so a
    /// caller with two separate deadlines can bound the work and the cleanup
    /// independently. Cleanup is attempted for every resolved failure before
    /// the return, exactly as [`RunOrchestrator::execute`] does; a caller that
    /// receives a token owns the cleanup.
    ///
    /// Two limits apply. Cancelling the future after the instance is allocated
    /// can drop it before cleanup starts, and a resolved failure whose
    /// detachment cannot be confirmed leaves the instance running so the cache
    /// is not lost. The guest unmount and the provider teardown are both
    /// performed by [`RunOrchestrator::teardown_observed`]. The benchmark's
    /// deadline-bounded variant bounds only the guest unmount with a caller
    /// deadline; the benchmark's outer timeout, not that deadline, bounds the
    /// provider teardown.
    ///
    /// # Parameters
    ///
    /// - `request`: instance and cache-volume settings for the run.
    /// - `source`: local workspace transferred to the guest.
    /// - `remote_command`: command executed on the guest.
    ///
    /// # Returns
    ///
    /// The [`CleanupToken`] that owns the instance and cache, together with the
    /// observed workload output.
    ///
    /// # Errors
    ///
    /// Returns [`RunError`] for a failure in any phase through the end of the
    /// post-workload probe, including a probe failure after the workload
    /// itself exited successfully; cleanup is attempted as described above.
    pub async fn execute_phases(
        &self,
        request: &InstanceRequest,
        source: &Utf8Path,
        remote_command: &str,
    ) -> Result<(CleanupToken, ObservedRun), RunError<B::Error>> {
        let handle = self
            .observe_async(PhaseKind::Allocate, self.backend.create(request))
            .await
            .map_err(|error| RunError::Provision(Box::new(error)))?;
        self.report_created(&handle, request);
        let networking = self
            .wait_for_ready_or_destroy(&handle, request.volume_id.as_deref())
            .await?;
        let phase = RunPhase {
            handle: &handle,
            networking: &networking,
            request,
            source,
            remote_command,
        };
        let observed = self.prepare_and_run(&phase).await?;

        Ok((
            CleanupToken {
                handle,
                volume_id: request.volume_id.clone(),
                networking,
                mount_path: self.syncer.config().volume_mount_path.clone(),
            },
            observed,
        ))
    }

    /// Unmounts the cache and tears down an instance returned by
    /// [`RunOrchestrator::execute_phases`].
    ///
    /// The token is authoritative for the instance, the cache volume and the
    /// mount path, so a cached run cannot skip the detach by supplying a
    /// different identifier or unmount a different directory. The guest unmount
    /// runs first because deleting the server with unflushed guest writes would
    /// lose them. Both calls share one teardown observation: it starts before
    /// the unmount and finishes after the provider teardown, and succeeds only
    /// when both succeeded.
    ///
    /// This method imposes no caller-supplied deadline on either cleanup:
    /// provider teardown runs until it finishes. The guest unmount is bounded
    /// by its own fixed cleanup budget only when the installed runner honours
    /// the deadline in `CommandRunner::run_until`. A runner that keeps the
    /// default `run_until` ignores that budget, and a hung remote command then
    /// blocks provider teardown until it returns.
    ///
    /// # Parameters
    ///
    /// - `cleanup`: token from [`RunOrchestrator::execute_phases`]; consuming it transfers
    ///   responsibility for destroying the instance to this call.
    ///
    /// # Returns
    ///
    /// `Ok(())` when the guest unmount is verified and the provider confirms
    /// the instance is gone.
    ///
    /// # Errors
    ///
    /// Returns [`RunError::Unmount`] when the cache could not be verified as
    /// unmounted, after attempting the provider teardown; the provider failure,
    /// if any, is kept as its source and its stage is named. Returns
    /// [`RunError::Teardown`] when the provider does not confirm the instance
    /// is gone, including the stage that failed.
    pub async fn teardown_observed(&self, cleanup: CleanupToken) -> Result<(), RunError<B::Error>> {
        self.teardown_with_syncer(cleanup, &self.syncer).await
    }

    /// Unmounts the cache and tears down an instance, bounding the guest
    /// unmount by `deadline`.
    ///
    /// A workload and its cleanup can have separate deadlines: work that
    /// finishes just before its own deadline must still be able to flush and
    /// unmount the cache. `deadline` replaces the runner installed on this
    /// orchestrator for the unmount call, so a runner that refuses to start
    /// work after its deadline cannot skip the guest flush. Provider teardown
    /// is unaffected and uses the backend directly.
    ///
    /// # Parameters
    ///
    /// - `cleanup`: token from [`RunOrchestrator::execute_phases`]; consuming it transfers
    ///   responsibility for destroying the instance to this call.
    /// - `deadline`: absolute time by which the guest unmount must finish.
    ///
    /// # Errors
    ///
    /// Returns the same failures as [`RunOrchestrator::teardown_observed`].
    pub(crate) async fn teardown_observed_until(
        &self,
        cleanup: CleanupToken,
        deadline: Instant,
    ) -> Result<(), RunError<B::Error>> {
        let cleanup_syncer = self
            .syncer
            .with_runner(DeadlineCommandRunner::new(deadline));
        self.teardown_with_syncer(cleanup, &cleanup_syncer).await
    }

    /// Performs the guest unmount and provider teardown with `syncer`.
    async fn teardown_with_syncer<R2>(
        &self,
        cleanup: CleanupToken,
        syncer: &Syncer<R2>,
    ) -> Result<(), RunError<B::Error>>
    where
        R2: CommandRunner,
    {
        let CleanupToken {
            handle,
            volume_id,
            networking,
            mount_path,
        } = cleanup;
        let cache_volume_id = volume_id.as_deref();
        let target = UnmountTarget {
            networking: &networking,
            volume_id: cache_volume_id,
            mount_path: &mount_path,
        };
        self.observe_async(PhaseKind::Teardown, async {
            let unmount = unmount_cache_with(syncer, self.env.as_ref(), target);
            let teardown = self.backend.teardown(&handle, cache_volume_id).await;
            let teardown_succeeded = teardown.is_ok();
            record_unmount(
                self.reporter.as_deref(),
                target,
                &unmount,
                Some(teardown_succeeded),
            );
            cleanup_result(unmount.note, teardown)
        })
        .await
    }

    /// Tears the instance down and returns `err` as text, with a note appended
    /// when the teardown also fails.
    ///
    /// A configured cache is flushed and unmounted first when the instance is
    /// reachable; teardown then attempts the provider path—stopping the server,
    /// detaching the volume, waiting for it to become `available`, and only
    /// then deleting the server. An unverified unmount still reaches provider
    /// teardown, and a failed detach can leave the instance in place.
    ///
    /// For example, `teardown` failing yields `"<err> (teardown also failed:
    /// ...)"` rather than discarding the original error.
    pub(super) async fn teardown_with_note<E: Display>(
        &self,
        instance: ProvisionedInstance<'_>,
        networking: Option<&InstanceNetworking>,
        err: &E,
    ) -> String {
        self.finish_teardown(instance, networking, err.to_string())
            .await
    }

    /// Performs the guest unmount and provider teardown as one observation and
    /// appends their outcomes to `message`.
    ///
    /// Both cleanup operations belong to the teardown phase, so the observation
    /// starts before the unmount and finishes after the provider teardown, and
    /// it succeeds only when both succeeded. Cleanup after a failure is still
    /// teardown work, so the observer sees its cost on every path rather than
    /// only on a clean run. The failure that triggered cleanup stays the
    /// primary message; the unmount and teardown outcomes are appended.
    async fn finish_teardown(
        &self,
        instance: ProvisionedInstance<'_>,
        networking: Option<&InstanceNetworking>,
        mut message: String,
    ) -> String {
        self.observer
            .observe(Observation::PhaseStarted(PhaseKind::Teardown));
        let started = Instant::now();
        let unmount_target = networking.map(|network| UnmountTarget {
            networking: network,
            volume_id: instance.volume_id,
            mount_path: self.syncer.config().volume_mount_path.as_str(),
        });
        let unmount = unmount_target
            .map(|target| unmount_cache_with(&self.syncer, self.env.as_ref(), target));
        let teardown = self
            .backend
            .teardown(instance.handle, instance.volume_id)
            .await;
        let teardown_succeeded = teardown.is_ok();
        if let (Some(target), Some(report)) = (unmount_target, unmount.as_ref()) {
            record_unmount(
                self.reporter.as_deref(),
                target,
                report,
                Some(teardown_succeeded),
            );
        }
        let unmount_note = unmount.and_then(|report| report.note);
        let succeeded = unmount_note.is_none() && teardown_succeeded;
        self.observer.observe(Observation::PhaseFinished {
            phase: PhaseKind::Teardown,
            duration: started.elapsed(),
            succeeded,
        });

        if let Some(note) = unmount_note {
            message = format!("{message} ({note})");
        }
        match teardown {
            Ok(()) => message,
            Err(failure) => {
                let reason = if failure.stage == crate::volume::TeardownStage::Detaching {
                    format!(
                        "cache detachment could not be confirmed and the instance was retained: {}",
                        failure.source
                    )
                } else {
                    failure.source.to_string()
                };
                append_teardown_note(message, Some(&reason))
            }
        }
    }

    /// Builds the step context shared by the post-readiness phases.
    pub(super) fn step_context<'a>(
        handle: &'a InstanceHandle,
        networking: &'a crate::backend::InstanceNetworking,
        request: &'a InstanceRequest,
    ) -> StepContext<'a> {
        StepContext {
            instance: ProvisionedInstance {
                handle,
                volume_id: request.volume_id.as_deref(),
            },
            networking,
        }
    }
}

/// Combines the guest unmount and provider teardown outcomes into one error.
///
/// A provider failure is kept as the error's source, and its stage is carried
/// alongside it, so callers can tell a failed stop from a failed destroy
/// without parsing text; an unmount failure stays in the message. The
/// completed workload is attached by [`RunOrchestrator::execute_observed`],
/// which owns the observed run.
fn cleanup_result<E>(
    unmount: Option<String>,
    teardown: Result<(), TeardownFailure<E>>,
) -> Result<(), RunError<E>>
where
    E: std::fmt::Display + std::error::Error + 'static,
{
    match (unmount, teardown) {
        (None, Ok(())) => Ok(()),
        (None, Err(failure)) => Err(RunError::Teardown {
            completed: None,
            stage: Some(failure.stage),
            source: failure.source,
        }),
        (Some(note), Ok(())) => Err(RunError::Unmount {
            message: note,
            source: None,
            stage: None,
            completed: None,
        }),
        (Some(note), Err(failure)) => Err(RunError::Unmount {
            message: format!("{note}; provider teardown also failed: {}", failure.source),
            source: Some(Box::new(failure.source)),
            stage: Some(failure.stage),
            completed: None,
        }),
    }
}
