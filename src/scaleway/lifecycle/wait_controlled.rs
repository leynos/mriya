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
        let mut saw_running = false;

        let networking = loop {
            if let Some(reason) = control.poll_stop() {
                return Ok(ReadinessWait::Stopped(reason));
            }
            let checked_at = std::time::Instant::now();
            if checked_at >= deadline && saw_running {
                return Err(ScalewayBackendError::MissingPublicIp {
                    instance_id: handle.id.clone(),
                });
            }
            if checked_at >= deadline {
                return Ok(ReadinessWait::TimedOut);
            }
            let server = match self.fetch_instance(handle).await {
                Ok(server) => server,
                Err(error) => {
                    return control
                        .poll_stop()
                        .map_or(Err(error), |reason| Ok(ReadinessWait::Stopped(reason)));
                }
            };
            if server.as_ref().is_some_and(Self::is_running) {
                saw_running = true;
            }
            if let Some(address) = server.as_ref().and_then(Self::running_public_address) {
                break InstanceNetworking {
                    public_ip: address,
                    ssh_port: self.ssh_port,
                };
            }
            if let Some(reason) = self.pause_controlled(control, deadline).await {
                return Ok(ReadinessWait::Stopped(reason));
            }
        };

        Ok(self.wait_for_tcp_ready(networking, deadline, control).await)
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

/// Reports the readiness outcome once the deadline has passed.
fn timeout_or_stopped(control: &RunControl) -> ReadinessWait {
    if control.stop_reason() == Some(StopReason::TimedOut) {
        ReadinessWait::Stopped(StopReason::TimedOut)
    } else {
        ReadinessWait::TimedOut
    }
}
