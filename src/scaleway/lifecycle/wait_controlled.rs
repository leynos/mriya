//! Controlled readiness polling for the Scaleway backend.
//!
//! The wait observes a shared run control without dropping the backend
//! lifecycle future: a stop or deadline returns a typed outcome so the caller
//! can still reach ownership-aware teardown.

use std::{net::IpAddr, str::FromStr, time::Duration};

use tokio::{net::TcpStream, time::timeout};

use super::{
    super::{ScalewayBackend, ScalewayBackendError},
    InstanceSnapshot,
    wait::SSH_CONNECT_TIMEOUT,
};
use crate::{
    backend::{InstanceHandle, InstanceNetworking, ReadinessWait},
    run_control::{RunControl, StopReason},
};

impl ScalewayBackend {
    /// Waits for TCP readiness while observing a shared run control.
    ///
    /// Each provider poll and connection attempt is bounded in flight, and no
    /// new one starts after a stop is recorded or the readiness budget expires.
    /// Returning a typed stop lets the caller reach teardown without dropping
    /// the backend lifecycle future.
    ///
    /// # Errors
    ///
    /// Returns the backend's provider error when readiness cannot be read, and
    /// [`ScalewayBackendError::MissingPublicIp`] for a running instance that
    /// never exposed an address before the budget expired.
    pub(in crate::scaleway) async fn wait_for_ready_controlled(
        &self,
        handle: &InstanceHandle,
        budget: Duration,
        control: &RunControl,
    ) -> Result<ReadinessWait, ScalewayBackendError> {
        let now = std::time::Instant::now();
        let budget_deadline = now + budget;
        let deadline = control.deadline().map_or(budget_deadline, |run_deadline| {
            run_deadline.min(budget_deadline)
        });
        let networking = match self.wait_for_networking(handle, deadline, control).await? {
            ReadyOutcome::Networking(networking) => networking,
            ReadyOutcome::Wait(wait) => return Ok(wait),
        };
        Ok(self.wait_for_tcp_ready(networking, deadline, control).await)
    }

    /// Polls provider state until the instance exposes a public address.
    async fn wait_for_networking(
        &self,
        handle: &InstanceHandle,
        deadline: std::time::Instant,
        control: &RunControl,
    ) -> Result<ReadyOutcome, ScalewayBackendError> {
        let mut saw_running = false;
        loop {
            if let Some(reason) = control.poll_stop() {
                return Ok(ReadyOutcome::Wait(ReadinessWait::Stopped(reason)));
            }
            if let Some(expired) = expired_readiness(deadline, saw_running, handle) {
                return expired;
            }
            let server = match self.fetch_for_readiness(handle, deadline, control).await? {
                FetchOutcome::Server(server) => server,
                FetchOutcome::Stopped(reason) => {
                    return Ok(ReadyOutcome::Wait(ReadinessWait::Stopped(reason)));
                }
            };
            if server.as_ref().is_some_and(Self::is_running) {
                saw_running = true;
            }
            if let Some(networking) = self.running_networking(server.as_ref()) {
                return Ok(ReadyOutcome::Networking(networking));
            }
            if let Some(reason) = self.pause_controlled(control, deadline).await {
                return Ok(ReadyOutcome::Wait(ReadinessWait::Stopped(reason)));
            }
        }
    }

    /// Fetches one provider snapshot within `deadline`, reporting a
    /// concurrent stop separately.
    async fn fetch_for_readiness(
        &self,
        handle: &InstanceHandle,
        deadline: std::time::Instant,
        control: &RunControl,
    ) -> Result<FetchOutcome, ScalewayBackendError> {
        match self.fetch_instance_before(handle, deadline.into()).await {
            Ok(server) => Ok(FetchOutcome::Server(server)),
            Err(error) => control
                .poll_stop()
                .map_or(Err(error), |reason| Ok(FetchOutcome::Stopped(reason))),
        }
    }

    /// Returns networking details for a snapshot exposing a public address.
    fn running_networking(
        &self,
        snapshot: Option<&InstanceSnapshot>,
    ) -> Option<InstanceNetworking> {
        snapshot
            .and_then(Self::running_public_address)
            .map(|public_ip| InstanceNetworking {
                public_ip,
                ssh_port: self.ssh_port,
            })
    }

    /// Returns whether a provider snapshot reports the instance running.
    fn is_running(snapshot: &InstanceSnapshot) -> bool { snapshot.state.as_str() == "running" }

    /// Returns the public address only when the instance is running.
    fn running_public_address(snapshot: &InstanceSnapshot) -> Option<IpAddr> {
        if Self::is_running(snapshot) {
            Self::public_address(snapshot)
        } else {
            None
        }
    }

    /// Returns the public address of a snapshot when it parses as an IP.
    fn public_address(snapshot: &InstanceSnapshot) -> Option<IpAddr> {
        snapshot
            .public_ip
            .as_ref()
            .and_then(|ip| IpAddr::from_str(ip).ok())
    }

    /// Waits until the public SSH port accepts TCP connections.
    async fn wait_for_tcp_ready(
        &self,
        networking: InstanceNetworking,
        deadline: std::time::Instant,
        control: &RunControl,
    ) -> ReadinessWait {
        let addr = (networking.public_ip, networking.ssh_port);
        loop {
            if let Some(reason) = control.poll_stop() {
                return ReadinessWait::Stopped(reason);
            }
            let remaining = deadline.saturating_duration_since(std::time::Instant::now());
            if remaining.is_zero() {
                return ReadinessWait::TimedOut;
            }
            let attempt =
                timeout(SSH_CONNECT_TIMEOUT.min(remaining), TcpStream::connect(addr)).await;
            if matches!(attempt, Ok(Ok(_))) {
                return ReadinessWait::Ready(networking);
            }
            if let Some(reason) = self.pause_controlled(control, deadline).await {
                return ReadinessWait::Stopped(reason);
            }
            if std::time::Instant::now() >= deadline {
                return timeout_or_stopped(control);
            }
        }
    }

    /// Pauses for one poll interval, bounded by the controlled deadline.
    async fn pause_controlled(
        &self,
        control: &RunControl,
        deadline: std::time::Instant,
    ) -> Option<StopReason> {
        let remaining = deadline.saturating_duration_since(std::time::Instant::now());
        if remaining.is_zero() {
            return None;
        }
        control.sleep(self.poll_interval.min(remaining)).await
    }
}

/// Outcome of waiting for the provider to expose a networking address.
enum ReadyOutcome {
    /// The instance has a public address and SSH port to connect to.
    Networking(InstanceNetworking),
    /// The wait ended with a stop or budget timeout.
    Wait(ReadinessWait),
}

/// Outcome of one provider snapshot read during readiness polling.
enum FetchOutcome {
    /// The latest provider snapshot, when the instance exists.
    Server(Option<InstanceSnapshot>),
    /// A stop was recorded while the read was in flight.
    Stopped(StopReason),
}

/// Returns the terminal readiness outcome once the deadline has passed.
fn expired_readiness(
    deadline: std::time::Instant,
    saw_running: bool,
    handle: &InstanceHandle,
) -> Option<Result<ReadyOutcome, ScalewayBackendError>> {
    if std::time::Instant::now() < deadline {
        return None;
    }
    if saw_running {
        return Some(Err(ScalewayBackendError::MissingPublicIp {
            instance_id: handle.id.clone(),
        }));
    }
    Some(Ok(ReadyOutcome::Wait(ReadinessWait::TimedOut)))
}

/// Reports the readiness outcome once the deadline has passed.
///
/// A stop recorded during the final connection attempt keeps its reason; the
/// budget timeout is reported only when no stop was recorded.
pub(in crate::scaleway) fn timeout_or_stopped(control: &RunControl) -> ReadinessWait {
    control
        .poll_stop()
        .map_or(ReadinessWait::TimedOut, ReadinessWait::Stopped)
}
