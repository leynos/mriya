//! Readiness and teardown wait helpers for the Scaleway backend.
//!
//! The polling loops are generic over an instance-fetch closure so unit
//! tests can drive the production loop bodies with scripted snapshots
//! instead of duplicating the algorithm against a fake backend.

use std::{future::Future, net::IpAddr, str::FromStr, time::Duration};

use tokio::{
    net::TcpStream,
    time::{Instant, sleep, timeout},
};

use super::{
    super::{ScalewayBackend, ScalewayBackendError},
    InstanceSnapshot,
    http::ListQuery,
};
use crate::{
    backend::{InstanceHandle, InstanceNetworking},
    ownership::ResourceRef,
};

/// Limit for a single TCP connection attempt when probing SSH readiness.
const SSH_CONNECT_TIMEOUT: Duration = Duration::from_secs(2);

impl ScalewayBackend {
    /// Maps the selected provider instance into the snapshot used by lifecycle
    /// polling, preserving absence and provider errors.
    ///
    /// The direct read is the normal path. A 404 falls back to an
    /// identity-checked listing, because a transient read failure and a real
    /// deletion look alike otherwise.
    ///
    /// For example, no match returns `Ok(None)` and lookup failures remain
    /// provider errors.
    pub(in crate::scaleway) async fn fetch_instance(
        &self,
        handle: &InstanceHandle,
    ) -> Result<Option<InstanceSnapshot>, ScalewayBackendError> {
        let resource = ResourceRef::server(&handle.id, &handle.zone);
        match self.get_server(&resource).await {
            Ok(server) if server.id == handle.id => Ok(Some(server.snapshot())),
            Ok(server) => Err(ScalewayBackendError::Provider {
                message: format!(
                    "get server returned {}, but {} was requested",
                    server.id, handle.id
                ),
            }),
            Err(ScalewayBackendError::NotFound { .. }) => {
                let servers = self
                    .list_servers(ListQuery {
                        zone: &handle.zone,
                        project_id: &self.config.default_project_id,
                        tag: None,
                    })
                    .await?;
                Ok(servers
                    .into_iter()
                    .find(|server| server.id == handle.id)
                    .map(|server| server.snapshot()))
            }
            Err(error) => Err(error),
        }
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
            wait_timeout: self.wait_timeout,
        };
        poll_for_public_ip(handle, settings, || self.fetch_instance(handle)).await
    }

    /// Probes the instance's SSH port until a TCP connection succeeds.
    ///
    /// This checks only that the port accepts connections, not that SSH
    /// authentication works.
    ///
    /// # Errors
    ///
    /// Returns `Timeout` if no connection succeeds before the backend's wait
    /// deadline.
    ///
    /// The deadline is checked only before each attempt, not while one is in
    /// flight. A connection that starts just before the deadline and completes
    /// after it still returns `Ok(())`, so the wait can overrun the configured
    /// budget by up to the per-attempt connection timeout. Do not treat the
    /// deadline as a hard upper bound on how long this call can take.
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
        let deadline = Instant::now() + self.wait_timeout;
        while Instant::now() <= deadline {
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
}

/// Timing and port parameters for the readiness polling loop.
#[derive(Clone, Copy)]
pub(super) struct PollSettings {
    /// SSH port reported in the returned networking details.
    pub(super) ssh_port: u16,
    /// Delay between provider polls.
    pub(super) poll_interval: Duration,
    /// Total time allowed before the poll gives up.
    pub(super) wait_timeout: Duration,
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
///     wait_timeout: Duration::from_millis(50),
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
        wait_timeout,
    } = settings;
    let deadline = Instant::now() + wait_timeout;
    let mut saw_running = false;

    while Instant::now() <= deadline {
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
/// elapses, in which case a residual timeout error is returned.
///
/// Production cleanup verifies absence through an identity-checked listing
/// rather than this loop, so the helper is compiled for the scripted polling
/// tests that pin the loop's timing behaviour (issue #58).
///
/// # Examples
///
/// The example is `ignore`d because the helper is crate-internal; the executed
/// equivalents live in `super::tests::wait`.
///
/// ```ignore
/// // The instance is already absent, so the first fetch settles the loop.
/// poll_until_gone(&handle, Duration::from_millis(1), Duration::from_millis(50), || {
///     ready(Ok(None))
/// })
/// .await?;
/// ```
#[cfg(test)]
pub(super) async fn poll_until_gone<F, Fut>(
    handle: &InstanceHandle,
    poll_interval: Duration,
    wait_timeout: Duration,
    mut fetch: F,
) -> Result<(), ScalewayBackendError>
where
    F: FnMut() -> Fut,
    Fut: Future<Output = Result<Option<InstanceSnapshot>, ScalewayBackendError>>,
{
    let deadline = Instant::now() + wait_timeout;
    while Instant::now() <= deadline {
        if fetch().await?.is_none() {
            return Ok(());
        }
        sleep(poll_interval).await;
    }

    Err(ScalewayBackendError::Timeout {
        action: String::from("wait_until_gone"),
        instance_id: handle.id.clone(),
    })
}
