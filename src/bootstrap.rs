//! The shared bootstrap readiness sequence for `run` and `init`.
//!
//! Both workflows start one budget, wait for the backend's TCP readiness,
//! authenticate as the configured user with whatever remains, and — on any
//! failure — detach a configured cache volume before tearing the instance
//! down. A failed detach retains the instance, because deleting an instance
//! can delete an attached volume. Keeping this in one unit makes the budget,
//! the retry hand-off and the teardown policy identical for both workflows.

use std::fmt::Display;

use mockable::Env;

use crate::{
    backend::{Backend, InstanceHandle, InstanceNetworking},
    readiness::{AccessReadiness, AccessReadinessFailure},
    sync::{CommandRunner, Syncer},
    teardown::append_teardown_note,
    volume::VolumeBackend,
};

/// Why the bootstrap sequence stopped.
pub(crate) enum BootstrapFailure<BackendError> {
    /// The backend reported a failure before the instance became reachable.
    Backend(BackendError),
    /// The shared budget expired during the backend wait.
    BackendTimeout,
    /// SSH did not authenticate as the configured user.
    Authentication(AccessReadinessFailure),
}

/// A bootstrap failure with the diagnostics from teardown and detach.
pub(crate) struct BootstrapReport<BackendError> {
    /// Which step failed.
    pub(crate) failure: BootstrapFailure<BackendError>,
    /// Message including any teardown or detach outcome.
    pub(crate) message: String,
}

/// The inputs the shared bootstrap sequence needs.
pub(crate) struct BootstrapInputs<'a, B, R: CommandRunner> {
    /// Backend that waits for TCP readiness and performs teardown.
    pub(crate) backend: &'a B,
    /// Syncer that runs the authenticated probe.
    pub(crate) syncer: &'a Syncer<R>,
    /// Instance or helper the workflow is bringing up.
    pub(crate) handle: &'a InstanceHandle,
    /// Cache volume attached to the instance, when one is configured.
    pub(crate) volume_id: Option<&'a str>,
    /// Budget shared by the TCP wait and authentication.
    pub(crate) readiness: AccessReadiness,
}

/// Runs the shared bootstrap sequence.
///
/// One budget covers the backend's public-IP and TCP waits and authentication.
/// A backend wait that outlives the budget fails the sequence; authentication
/// receives only the remaining time. Any failure detaches a configured cache
/// volume first and then destroys the instance. When the detach fails, the
/// instance is retained and the message says so, because deleting an instance
/// can delete an attached volume.
///
/// # Errors
///
/// Returns a [`BootstrapReport`] describing the failed step and the teardown
/// outcome.
pub(crate) async fn wait_for_readiness<B, R>(
    inputs: BootstrapInputs<'_, B, R>,
    env: &(impl Env + ?Sized),
) -> Result<InstanceNetworking, BootstrapReport<B::Error>>
where
    B: Backend + VolumeBackend,
    R: CommandRunner,
{
    let BootstrapInputs {
        backend,
        syncer,
        handle,
        volume_id,
        readiness,
    } = inputs;
    let started = tokio::time::Instant::now();
    let budget = readiness.budget();
    let networking = match tokio::time::timeout(budget, backend.wait_for_ready(handle)).await {
        Ok(Ok(networking)) => networking,
        Ok(Err(source)) => {
            let message = source.to_string();
            return Err(teardown(
                backend,
                TeardownTarget {
                    handle,
                    volume_id,
                    message,
                },
                BootstrapFailure::Backend(source),
            )
            .await);
        }
        Err(_) => {
            let message = format!(
                "the shared bootstrap budget of {budget:?} expired before the instance became TCP-ready"
            );
            return Err(teardown(
                backend,
                TeardownTarget {
                    handle,
                    volume_id,
                    message,
                },
                BootstrapFailure::BackendTimeout,
            )
            .await);
        }
    };
    let remaining = readiness.remaining_after(started.elapsed());
    match syncer
        .wait_for_authenticated_ssh_with_env(&networking, remaining, env)
        .await
    {
        Ok(()) => Ok(networking),
        Err(source) => {
            let message = source.to_string();
            Err(teardown(
                backend,
                TeardownTarget {
                    handle,
                    volume_id,
                    message,
                },
                BootstrapFailure::Authentication(source),
            )
            .await)
        }
    }
}

/// Detaches a configured cache volume and destroys the instance.
///
/// A failed detach returns the message unchanged except for the single
/// [`detach_failure_note`] suffix, and the instance is left running so its
/// attached volume cannot be deleted with it.
async fn teardown<B>(
    backend: &B,
    target: TeardownTarget<'_>,
    failure: BootstrapFailure<B::Error>,
) -> BootstrapReport<B::Error>
where
    B: Backend + VolumeBackend,
{
    if let Some(cache_volume) = target.volume_id
        && let Err(detach) = backend.detach_volume(target.handle, cache_volume).await
    {
        return BootstrapReport {
            failure,
            message: format!("{}{}", target.message, detach_failure_note(&detach)),
        };
    }
    let teardown = backend.destroy(target.handle.clone()).await.err();
    BootstrapReport {
        failure,
        message: append_teardown_note(target.message, teardown.as_ref()),
    }
}

/// What teardown needs about the failing bootstrap.
struct TeardownTarget<'a> {
    /// Instance or helper being torn down.
    handle: &'a InstanceHandle,
    /// Cache volume attached to it, when one is configured.
    volume_id: Option<&'a str>,
    /// Message describing the primary failure.
    message: String,
}

/// Describes a failed cache detach that left the instance running.
///
/// One helper owns the wording, so the run and init diagnostics always state
/// the same reason for retaining the instance.
pub(crate) fn detach_failure_note(err: &impl Display) -> String {
    format!(
        " (cache detach failed: {err}; the instance was retained because its cache volume is \\
         still attached)"
    )
}
