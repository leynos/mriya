//! The shared bootstrap readiness sequence for `run` and `init`.
//!
//! Both workflows start one budget, wait for the backend's TCP readiness, and
//! authenticate as the configured user with whatever remains. Cleanup is
//! deliberately separate: each workflow's single exit runs ownership-aware
//! cleanup from its ledger, so a failed readiness step and its teardown are
//! reported as different phases.

use std::time::Duration;

use mockable::Env;

use crate::{
    backend::{Backend, InstanceHandle, InstanceNetworking, ReadinessWait},
    readiness::{AccessReadiness, AccessReadinessFailure},
    run_control::{RunControl, StopReason},
    sync::{CommandRunner, ControlledReadinessFailure, ReadinessCall, Syncer},
    volume::VolumeBackend,
};

/// Why the bootstrap sequence stopped.
pub(crate) enum BootstrapFailure<BackendError> {
    /// The backend reported a failure before the instance became reachable.
    Backend(BackendError),
    /// The shared budget expired during the backend wait.
    BackendTimeout,
    /// A shared run control recorded a stop before readiness completed.
    Stopped {
        /// Recorded stop reason deciding the exit status.
        reason: StopReason,
    },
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
    /// Optional run control whose stop and deadline bound the wait.
    pub(crate) control: Option<&'a RunControl>,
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
        control,
    } = inputs;
    if let Some(reason) = control.and_then(RunControl::poll_stop) {
        return Err(stopped(reason, String::new()));
    }
    let started = tokio::time::Instant::now();
    let budget = readiness.budget();
    let networking = wait_for_backend_ready(backend, handle, control, budget).await?;
    let remaining = readiness.remaining_after(started.elapsed());
    let readiness_call = ReadinessCall { env, control };
    match syncer
        .wait_for_authenticated_ssh_controlled_with_env(&networking, remaining, &readiness_call)
        .await
    {
        Ok(()) => Ok(networking),
        Err(ControlledReadinessFailure::Stopped { reason, stop_note }) => Err(BootstrapStop {
            message: format!("SSH readiness stopped because the run was {reason}{stop_note}"),
            failure: BootstrapFailure::Stopped { reason },
        }),
        Err(ControlledReadinessFailure::Failure(source)) => Err(BootstrapStop {
            message: source.to_string(),
            failure: BootstrapFailure::Authentication(source),
        }),
    }
}

/// Waits for backend TCP readiness under the optional shared control.
async fn wait_for_backend_ready<B>(
    backend: &B,
    handle: &InstanceHandle,
    control: Option<&RunControl>,
    budget: Duration,
) -> Result<InstanceNetworking, BootstrapStop<B::Error>>
where
    B: Backend + VolumeBackend,
{
    let Some(run_control) = control else {
        let result = tokio::time::timeout(budget, backend.wait_for_ready(handle)).await;
        return match result {
            Ok(Ok(networking)) => Ok(networking),
            Ok(Err(source)) => Err(backend_failure(source)),
            Err(_) => Err(budget_timeout(budget)),
        };
    };
    match backend
        .wait_for_ready_controlled(handle, budget, run_control)
        .await
    {
        Ok(ReadinessWait::Ready(networking)) => Ok(networking),
        Ok(ReadinessWait::Stopped(reason)) => Err(stopped(reason, String::new())),
        Ok(ReadinessWait::TimedOut) => Err(budget_timeout(budget)),
        Err(source) => {
            if let Some(reason) = run_control.poll_stop() {
                return Err(stopped(reason, String::new()));
            }
            Err(backend_failure(source))
        }
    }
}

/// Builds the stop outcome for `reason`.
fn stopped<BackendError>(reason: StopReason, stop_note: String) -> BootstrapStop<BackendError> {
    BootstrapStop {
        message: format!("readiness wait stopped because the run was {reason}{stop_note}"),
        failure: BootstrapFailure::Stopped { reason },
    }
}

/// Builds the backend failure outcome.
fn backend_failure<BackendError: std::fmt::Display>(
    source: BackendError,
) -> BootstrapStop<BackendError> {
    BootstrapStop {
        message: source.to_string(),
        failure: BootstrapFailure::Backend(source),
    }
}

/// Builds the shared-budget timeout outcome.
fn budget_timeout<BackendError>(budget: Duration) -> BootstrapStop<BackendError> {
    BootstrapStop {
        message: format!(
            "the shared bootstrap budget of {budget:?} expired before the instance became TCP-ready"
        ),
        failure: BootstrapFailure::BackendTimeout,
    }
}
