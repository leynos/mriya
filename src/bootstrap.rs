//! The shared bootstrap readiness sequence for `run` and `init`.
//!
//! Both workflows start one budget, wait for the backend's TCP readiness,
//! authenticate as the configured user with whatever remains, and — on any
//! failure — detach a configured cache volume before tearing the instance
//! down. A failed detach retains the instance and reports that detachment
//! could not be confirmed, because deleting an instance can delete an attached
//! volume. Keeping this in one unit makes the budget, the retry hand-off and
//! the teardown policy identical for both workflows.

use mockable::Env;

use crate::{
    backend::{Backend, InstanceHandle, InstanceNetworking},
    readiness::{AccessReadiness, AccessReadinessFailure},
    sync::{CommandRunner, Syncer},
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

/// A failed bootstrap step and its primary diagnostic.
pub(crate) struct BootstrapStop<BackendError> {
    /// Which step failed.
    pub(crate) failure: BootstrapFailure<BackendError>,
    /// Message describing the failed step, before cleanup.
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
    /// Budget shared by the TCP wait and authentication.
    pub(crate) readiness: AccessReadiness,
}

/// Runs the shared bootstrap sequence up to authenticated readiness.
///
/// One budget covers the backend's public-IP and TCP waits and authentication.
/// A backend wait that outlives the budget fails the sequence; authentication
/// receives only the remaining time. Cleanup is deliberately separate, so a
/// caller can report the failed readiness step and the teardown as different
/// phases.
///
/// # Errors
///
/// Returns a [`BootstrapStop`] naming the failed step and its diagnostic.
pub(crate) async fn wait_for_readiness<B, R>(
    inputs: BootstrapInputs<'_, B, R>,
    env: &(impl Env + ?Sized),
) -> Result<InstanceNetworking, BootstrapStop<B::Error>>
where
    B: Backend + VolumeBackend,
    R: CommandRunner,
{
    let BootstrapInputs {
        backend,
        syncer,
        handle,
        readiness,
    } = inputs;
    let started = tokio::time::Instant::now();
    let budget = readiness.budget();
    let networking = match tokio::time::timeout(budget, backend.wait_for_ready(handle)).await {
        Ok(Ok(networking)) => networking,
        Ok(Err(source)) => {
            return Err(BootstrapStop {
                message: source.to_string(),
                failure: BootstrapFailure::Backend(source),
            });
        }
        Err(_) => {
            return Err(BootstrapStop {
                message: format!(
                    "the shared bootstrap budget of {budget:?} expired before the instance became TCP-ready"
                ),
                failure: BootstrapFailure::BackendTimeout,
            });
        }
    };
    let remaining = readiness.remaining_after(started.elapsed());
    match syncer
        .wait_for_authenticated_ssh_with_env(&networking, remaining, env)
        .await
    {
        Ok(()) => Ok(networking),
        Err(source) => Err(BootstrapStop {
            message: source.to_string(),
            failure: BootstrapFailure::Authentication(source),
        }),
    }
}
