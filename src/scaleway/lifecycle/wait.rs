//! Readiness and teardown wait helpers for the Scaleway backend.
//!
//! The polling loops are generic over an instance-fetch closure so unit
//! tests can drive the production loop bodies with scripted snapshots
//! instead of duplicating the algorithm against a fake backend.

use std::{future::Future, net::IpAddr, str::FromStr, time::Duration};

use tokio::{
    net::TcpStream,
    time::{sleep, timeout},
};

#[cfg(test)]
use super::deadline::deadline_after;
use super::{
    super::{ScalewayBackend, ScalewayBackendError},
    InstanceSnapshot,
    deadline::has_passed,
};
use crate::backend::{InstanceHandle, InstanceNetworking};

/// Limit for a single TCP connection attempt when probing SSH readiness.
pub(super) const SSH_CONNECT_TIMEOUT: Duration = Duration::from_secs(2);

impl ScalewayBackend {
    /// Maps the selected provider instance into the snapshot used by lifecycle
    /// polling, preserving absence and provider errors.
    /// For example, no match returns `Ok(None)` and lookup failures remain
    /// provider errors.
    pub(in crate::scaleway) async fn fetch_instance(
        &self,
        handle: &InstanceHandle,
    ) -> Result<Option<InstanceSnapshot>, ScalewayBackendError> {
        let instance = self.list_instance(handle).await?;

        Ok(instance.map(|server| server.snapshot_ref()))
    }

    /// Fetches one provider snapshot within `deadline`.
    ///
    /// Readiness passes supply their own cutoff so a provider read or
    /// pagination cannot outlast the readiness budget. Returns `None` when the
    /// deadline closed before a complete listing was observed.
    pub(in crate::scaleway) async fn fetch_instance_before(
        &self,
        handle: &InstanceHandle,
        deadline: tokio::time::Instant,
    ) -> Result<Option<InstanceSnapshot>, ScalewayBackendError> {
        let instance = self.list_instance_before(handle, deadline).await?;

        Ok(instance.map(|server| server.snapshot_ref()))
    }

    /// Polls the provider until the instance is running with a public IP.
    ///
    /// For example, a running snapshot with an invalid or missing address
    /// yields `MissingPublicIp` after the configured wait period.
    pub(in crate::scaleway) async fn wait_for_public_ip(
        &self,
        handle: &InstanceHandle,
    ) -> Result<InstanceNetworking, ScalewayBackendError> {
        let settings = PollSettings {
            ssh_port: self.ssh_port,
            poll_interval: self.poll_interval,
            wait_deadline: self.wait_deadline(),
        };
        poll_for_public_ip(handle, settings, || self.fetch_instance(handle)).await
    }

    /// Probes the instance's SSH port until a TCP connection succeeds.
    ///
    /// This checks only that the port accepts connections, not that SSH
    /// authentication works. A first-boot script may install the configured
    /// account's key several seconds after the port opens, so the run and init
    /// orchestrators follow this pre-gate with an authenticated probe as the
    /// configured user.
    ///
    /// # Errors
    ///
    /// Returns `Timeout` if no connection succeeds before the backend's wait
    /// deadline.
    ///
    /// The deadline is checked only before each attempt, not while one is in
    /// flight, and a failed final attempt is still followed by a whole polling
    /// interval before the loop rechecks the deadline. A connection that starts
    /// just before the deadline and completes after it still returns `Ok(())`,
    /// and a timeout path can overrun the configured budget by the in-flight
    /// attempt plus one interval. Do not treat the deadline as a hard upper
    /// bound on how long this call can take.
    ///
    /// # Examples
    ///
    /// ```ignore
    /// // A reachable port succeeds without returning details; the ready
    /// // networking is already held by the caller.
    /// let networking = backend.wait_for_public_ip(&handle).await?;
    /// backend.wait_for_ssh_ready(&handle, &networking).await?;
    ///
    /// // An unreachable port reports a timeout. This is a separate attempt
    /// // against details whose port does not accept connections; reusing the
    /// // reachable `networking` above would simply succeed again.
    /// let unreachable = InstanceNetworking { .. };
    /// let err = backend
    ///     .wait_for_ssh_ready(&handle, &unreachable)
    ///     .await
    ///     .unwrap_err();
    /// assert!(matches!(err, ScalewayBackendError::Timeout { .. }));
    /// ```
    pub(in crate::scaleway) async fn wait_for_ssh_ready(
        &self,
        handle: &InstanceHandle,
        networking: &InstanceNetworking,
    ) -> Result<(), ScalewayBackendError> {
        let deadline = self.wait_deadline();
        while !has_passed(deadline) {
            let addr = (networking.public_ip, networking.ssh_port);
            let connect = timeout(SSH_CONNECT_TIMEOUT, TcpStream::connect(addr)).await;
            if matches!(connect, Ok(Ok(_))) {
                return Ok(());
            }
            sleep(self.poll_interval).await;
        }

        Err(ScalewayBackendError::Timeout {
            action: String::from("wait_for_ssh_ready"),
            instance_id: handle.id.clone(),
        })
    }

    /// Polls the provider after deletion until the instance is no longer
    /// listed.
    ///
    /// For example, an empty provider result returns `Ok(())`; a resource that
    /// remains listed through the deadline returns `ResidualResource`.
    pub(in crate::scaleway) async fn wait_until_gone(
        &self,
        handle: &InstanceHandle,
    ) -> Result<(), ScalewayBackendError> {
        poll_until_gone_until(handle, self.poll_interval, self.wait_deadline(), || {
            self.fetch_instance(handle)
        })
        .await
    }

    /// Polls the provider until the instance reports `stopped` or disappears.
    ///
    /// A running server rejects the raw delete used by teardown, so a rollback
    /// that has asked the provider to stop the server must wait here before
    /// deleting it. The outcome distinguishes a stopped server from one that
    /// vanished during the wait, because only the former still needs a delete.
    ///
    /// # Errors
    ///
    /// Returns [`ScalewayBackendError::Timeout`] when the instance neither
    /// stops nor disappears before the backend's wait deadline, and a provider
    /// error when the state cannot be read.
    ///
    /// For example, a snapshot that reports `stopping` and then `stopped`
    /// yields [`ShutdownOutcome::Stopped`], while one that disappears yields
    /// [`ShutdownOutcome::Gone`].
    pub(in crate::scaleway) async fn wait_until_stopped(
        &self,
        handle: &InstanceHandle,
    ) -> Result<ShutdownOutcome, ScalewayBackendError> {
        let deadline = self.wait_deadline();
        while !has_passed(deadline) {
            match self.fetch_instance(handle).await? {
                Some(server) if server.state.as_str() == "stopped" => {
                    return Ok(ShutdownOutcome::Stopped);
                }
                None => return Ok(ShutdownOutcome::Gone),
                Some(_) => sleep(self.poll_interval).await,
            }
        }

        Err(ScalewayBackendError::Timeout {
            action: String::from("wait_until_stopped"),
            instance_id: handle.id.clone(),
        })
    }
}

/// How a shutdown wait ended.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(in crate::scaleway) enum ShutdownOutcome {
    /// The provider reports the instance stopped and ready for deletion.
    Stopped,
    /// The instance is no longer listed, so it needs no delete.
    Gone,
}

/// Timing and port parameters for the readiness polling loop.
#[derive(Clone, Copy)]
pub(super) struct PollSettings {
    /// SSH port reported in the returned networking details.
    pub(super) ssh_port: u16,
    /// Delay between provider polls.
    pub(super) poll_interval: Duration,
    /// Absolute time at which the poll gives up.
    pub(super) wait_deadline: tokio::time::Instant,
}

/// Polls `fetch` until the instance reports a running state with a parseable
/// public IP, or the timeout elapses.
///
/// Returns [`ScalewayBackendError::MissingPublicIp`] when a running instance
/// never exposed an address, and [`ScalewayBackendError::Timeout`] when the
/// instance never reached the running state.
///
/// # Examples
///
/// The example is marked `ignore` because the helper is crate-internal and so
/// is unreachable from a doctest; the equivalent assertions run as unit tests
/// in `super::tests::wait`.
///
/// ```ignore
/// let mut script = VecDeque::from(vec![
///     snapshot("id", "starting", [], None),
///     snapshot("id", "running", [], Some("192.0.2.10")),
/// ]);
/// let settings = PollSettings {
///     ssh_port: 22,
///     poll_interval: Duration::from_millis(1),
///     wait_deadline: tokio::time::Instant::now() + Duration::from_millis(50),
/// };
/// let networking = poll_for_public_ip(&handle, settings, || {
///     ready(Ok(script.pop_front()))
/// })
/// .await?;
/// assert_eq!(networking.public_ip, IpAddr::from_str("192.0.2.10")?);
/// assert_eq!(networking.ssh_port, 22);
/// ```
pub(super) async fn poll_for_public_ip<F, Fut>(
    handle: &InstanceHandle,
    settings: PollSettings,
    mut fetch: F,
) -> Result<InstanceNetworking, ScalewayBackendError>
where
    F: FnMut() -> Fut,
    Fut: Future<Output = Result<Option<InstanceSnapshot>, ScalewayBackendError>>,
{
    let PollSettings {
        ssh_port,
        poll_interval,
        wait_deadline: deadline,
    } = settings;
    let mut saw_running = false;

    while !has_passed(deadline) {
        let Some(server) = fetch().await? else {
            sleep(poll_interval).await;
            continue;
        };

        if server.state.as_str() != "running" {
            sleep(poll_interval).await;
            continue;
        }

        saw_running = true;

        if let Some(address) = server
            .public_ip
            .as_ref()
            .and_then(|ip| IpAddr::from_str(ip).ok())
        {
            return Ok(InstanceNetworking {
                public_ip: address,
                ssh_port,
            });
        }

        sleep(poll_interval).await;
    }

    if saw_running {
        return Err(ScalewayBackendError::MissingPublicIp {
            instance_id: handle.id.clone(),
        });
    }

    Err(ScalewayBackendError::Timeout {
        action: "wait_for_ready".to_owned(),
        instance_id: handle.id.clone(),
    })
}

/// Polls `fetch` until the instance is no longer listed, or the timeout
/// elapses, in which case [`ScalewayBackendError::ResidualResource`] is
/// returned.
///
/// # Examples
///
/// As with [`poll_for_public_ip`], the example is `ignore`d because the helper
/// is crate-internal; the executed equivalents live in `super::tests::wait`.
///
/// ```ignore
/// // The instance is already absent, so the first fetch settles the loop.
/// poll_until_gone(
///     &handle,
///     Duration::from_millis(1),
///     Duration::from_millis(50),
///     || ready(Ok(None)),
/// )
/// .await?;
///
/// // A snapshot that never disappears exhausts the timeout instead.
/// let residual = poll_until_gone(
///     &handle,
///     Duration::from_millis(1),
///     Duration::from_millis(2),
///     || ready(Ok(Some(snapshot("id", "running", [], None)))),
/// )
/// .await;
/// assert!(matches!(
///     residual,
///     Err(ScalewayBackendError::ResidualResource { .. })
/// ));
/// ```
#[cfg(test)]
pub(super) async fn poll_until_gone<F, Fut>(
    handle: &InstanceHandle,
    poll_interval: Duration,
    wait_timeout: Duration,
    fetch: F,
) -> Result<(), ScalewayBackendError>
where
    F: FnMut() -> Fut,
    Fut: Future<Output = Result<Option<InstanceSnapshot>, ScalewayBackendError>>,
{
    poll_until_gone_until(handle, poll_interval, deadline_after(wait_timeout), fetch).await
}

/// Polls `fetch` until the instance is no longer listed, or `deadline` passes.
pub(super) async fn poll_until_gone_until<F, Fut>(
    handle: &InstanceHandle,
    poll_interval: Duration,
    deadline: tokio::time::Instant,
    mut fetch: F,
) -> Result<(), ScalewayBackendError>
where
    F: FnMut() -> Fut,
    Fut: Future<Output = Result<Option<InstanceSnapshot>, ScalewayBackendError>>,
{
    while !has_passed(deadline) {
        if fetch().await?.is_none() {
            return Ok(());
        }
        sleep(poll_interval).await;
    }

    Err(ScalewayBackendError::ResidualResource {
        instance_id: handle.id.clone(),
    })
}
