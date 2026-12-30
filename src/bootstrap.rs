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
        return Err(stopped(reason, ""));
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
        Ok(ReadinessWait::Stopped(reason)) => Err(stopped(reason, "")),
        Ok(ReadinessWait::TimedOut) => {
            // The wait may have hit the run deadline rather than its own
            // readiness budget. Poll first so a run timeout maps to exit 124
            // instead of the generic backend-budget failure.
            if let Some(reason) = run_control.poll_stop() {
                return Err(stopped(reason, ""));
            }
            Err(budget_timeout(budget))
        }
        Err(source) => {
            if let Some(reason) = run_control.poll_stop() {
                return Err(stopped(reason, ""));
            }
            Err(backend_failure(source))
        }
    }
}

/// Builds the stop outcome for `reason`.
fn stopped<BackendError>(reason: StopReason, stop_note: &str) -> BootstrapStop<BackendError> {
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

#[cfg(test)]
mod tests {
    //! Unit tests for the shared readiness wait boundary.

    use std::net::{IpAddr, Ipv4Addr};

    use super::*;
    use crate::{
        backend::{BackendFuture, InstanceRequest},
        ownership::ResourceLedger,
    };

    /// Backend error used by the bootstrap test double.
    #[derive(Debug, thiserror::Error)]
    #[error("fake bootstrap backend failure")]
    struct FakeBackendError;

    /// Backend whose controlled wait reports a plain budget timeout even when
    /// the run control's deadline has passed.
    struct TimedOutBackend;

    impl Backend for TimedOutBackend {
        type Error = FakeBackendError;

        fn preflight<'a>(
            &'a self,
            _request: &'a InstanceRequest,
        ) -> BackendFuture<'a, crate::boot_volume::BootVolumePlan, Self::Error> {
            Box::pin(async { Err(FakeBackendError) })
        }

        fn create<'a>(
            &'a self,
            _request: &'a InstanceRequest,
            _ledger: &'a ResourceLedger,
        ) -> BackendFuture<'a, InstanceHandle, Self::Error> {
            Box::pin(async { Err(FakeBackendError) })
        }

        fn wait_for_ready<'a>(
            &'a self,
            _handle: &'a InstanceHandle,
        ) -> BackendFuture<'a, InstanceNetworking, Self::Error> {
            Box::pin(async {
                Ok(InstanceNetworking {
                    public_ip: IpAddr::V4(Ipv4Addr::LOCALHOST),
                    ssh_port: 22,
                })
            })
        }

        fn destroy(&self, _handle: InstanceHandle) -> BackendFuture<'_, (), Self::Error> {
            Box::pin(async { Ok(()) })
        }

        fn cleanup<'a>(
            &'a self,
            _ledger: &'a ResourceLedger,
        ) -> BackendFuture<'a, crate::cleanup::CleanupReport, crate::cleanup::CleanupFailure>
        {
            Box::pin(async { Ok(crate::cleanup::CleanupReport::default()) })
        }

        fn wait_for_ready_controlled<'a>(
            &'a self,
            _handle: &'a InstanceHandle,
            _budget: Duration,
            _control: &'a RunControl,
        ) -> BackendFuture<'a, ReadinessWait, Self::Error> {
            Box::pin(async { Ok(ReadinessWait::TimedOut) })
        }
    }

    impl crate::volume::VolumeBackend for TimedOutBackend {
        fn device_ref(&self, volume_id: &str) -> crate::volume::DeviceRef {
            crate::volume::DeviceRef::new(volume_id)
        }

        fn create_volume<'a>(
            &'a self,
            _request: &'a crate::volume::VolumeRequest,
            _ledger: &'a ResourceLedger,
        ) -> BackendFuture<'a, crate::volume::VolumeHandle, Self::Error> {
            Box::pin(async { Err(FakeBackendError) })
        }
    }

    /// A backend budget timeout after the run deadline must report the
    /// recorded run timeout rather than the generic shared-budget failure.
    #[tokio::test]
    async fn a_timed_out_wait_after_the_run_deadline_reports_the_run_timeout() {
        let control = RunControl::with_deadline(std::time::Instant::now());
        let handle = InstanceHandle {
            id: String::from("srv"),
            zone: String::from("zone"),
            boot_volume: None,
        };

        let result = wait_for_backend_ready(
            &TimedOutBackend,
            &handle,
            Some(&control),
            Duration::from_secs(5),
        )
        .await;

        let Err(error) = result else {
            panic!("the timed-out wait must fail");
        };
        assert!(
            matches!(
                error.failure,
                BootstrapFailure::Stopped {
                    reason: StopReason::TimedOut
                }
            ),
            "{}",
            error.message
        );
    }

    /// Without a control deadline, a backend timeout stays the shared-budget
    /// failure.
    #[tokio::test]
    async fn a_timed_out_wait_without_a_run_deadline_reports_the_budget() {
        let control = RunControl::new();
        let handle = InstanceHandle {
            id: String::from("srv"),
            zone: String::from("zone"),
            boot_volume: None,
        };

        let result = wait_for_backend_ready(
            &TimedOutBackend,
            &handle,
            Some(&control),
            Duration::from_secs(5),
        )
        .await;

        let Err(error) = result else {
            panic!("the timed-out wait must fail");
        };
        assert!(
            matches!(error.failure, BootstrapFailure::BackendTimeout),
            "{}",
            error.message
        );
    }
}
