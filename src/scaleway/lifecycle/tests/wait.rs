//! Tests for Scaleway readiness and teardown wait loops.
//!
//! The polling loops are exercised directly through the production
//! `poll_for_public_ip` and `poll_until_gone` helpers with scripted fetch
//! closures, so mutations to the loop bodies are observable. Kills the
//! wait-loop survivors tracked in #58.

use std::{
    collections::VecDeque,
    future::{Ready, ready},
    net::IpAddr,
    str::FromStr,
    time::Duration,
};

use rstest::rstest;

use super::{
    super::wait::{PollSettings, poll_for_public_ip, poll_until_gone},
    InstanceSnapshot,
    handle,
};
use crate::{
    backend::{InstanceHandle, InstanceNetworking},
    scaleway::{DEFAULT_SSH_PORT, ScalewayBackend, ScalewayBackendError, types::Action},
};

type FetchResult = Result<Option<InstanceSnapshot>, ScalewayBackendError>;

const POLL_INTERVAL: Duration = Duration::from_millis(1);
const WAIT_TIMEOUT: Duration = Duration::from_millis(50);

/// Uses short polling intervals with a caller-selected test deadline.
fn poll_settings(wait_timeout: Duration) -> PollSettings {
    PollSettings {
        ssh_port: DEFAULT_SSH_PORT,
        poll_interval: POLL_INTERVAL,
        wait_deadline: tokio::time::Instant::now() + wait_timeout,
    }
}

/// Returns a fetch closure yielding the given snapshots in order, then
/// `None` once the script is exhausted.
fn scripted_fetch(snapshots: Vec<Option<InstanceSnapshot>>) -> impl FnMut() -> Ready<FetchResult> {
    let mut queue = VecDeque::from(snapshots);
    move || ready(Ok(queue.pop_front().unwrap_or(None)))
}

/// Skips an earlier `starting` snapshot and returns networking once running.
#[rstest]
#[tokio::test(start_paused = true)]
async fn wait_for_public_ip_returns_networking_once_running(handle: InstanceHandle) {
    let fetch = scripted_fetch(vec![
        Some(super::snapshot(
            "id",
            "starting",
            Vec::<Action>::new(),
            None,
        )),
        Some(super::snapshot(
            "id",
            "running",
            Vec::<Action>::new(),
            Some("192.0.2.10"),
        )),
    ]);
    let networking = poll_for_public_ip(&handle, poll_settings(WAIT_TIMEOUT), fetch)
        .await
        .expect("running snapshot should expose networking");
    let expected_ip = IpAddr::from_str("192.0.2.10").expect("test address should parse");
    assert_eq!(networking.public_ip, expected_ip);
    assert_eq!(networking.ssh_port, DEFAULT_SSH_PORT);
}

/// Distinguishes a running instance without an address from a readiness
/// timeout.
#[rstest]
#[tokio::test(start_paused = true)]
async fn wait_for_public_ip_returns_missing_ip(handle: InstanceHandle) {
    let fetch = scripted_fetch(vec![
        Some(super::snapshot("id", "running", Vec::<Action>::new(), None)),
        Some(super::snapshot("id", "running", Vec::<Action>::new(), None)),
    ]);
    let result = poll_for_public_ip(&handle, poll_settings(Duration::from_millis(5)), fetch).await;
    assert!(
        matches!(result, Err(ScalewayBackendError::MissingPublicIp { .. })),
        "unexpected wait_for_public_ip outcome: {result:?}"
    );
}

/// Confirms absent and starting snapshots exhaust the configured deadline.
#[rstest]
#[tokio::test(start_paused = true)]
async fn wait_for_public_ip_times_out_when_never_running(handle: InstanceHandle) {
    let fetch = scripted_fetch(vec![
        None,
        Some(super::snapshot(
            "id",
            "starting",
            Vec::<Action>::new(),
            None,
        )),
    ]);
    let started = tokio::time::Instant::now();
    let result = poll_for_public_ip(&handle, poll_settings(Duration::from_millis(5)), fetch).await;
    assert!(
        matches!(result, Err(ScalewayBackendError::Timeout { ref action, ref instance_id })
            if action == "wait_for_ready" && instance_id == "id"),
        "unexpected readiness outcome: {result:?}"
    );
    assert!(started.elapsed() >= Duration::from_millis(5));
}

/// Treats an absent provider snapshot as successful teardown.
#[rstest]
#[tokio::test(start_paused = true)]
async fn wait_until_gone_returns_ok_when_instance_absent(handle: InstanceHandle) {
    let fetch = scripted_fetch(vec![None]);
    let result = poll_until_gone(&handle, POLL_INTERVAL, WAIT_TIMEOUT, fetch).await;
    assert!(
        result.is_ok(),
        "expected Ok for absent instance: {result:?}"
    );
}

/// Reports a residual resource when the instance remains listed until timeout.
#[rstest]
#[tokio::test(start_paused = true)]
async fn wait_until_gone_times_out_on_residual(handle: InstanceHandle) {
    let snapshot = super::snapshot("id", "running", Vec::<Action>::new(), None);
    let fetch = move || ready(Ok(Some(snapshot.clone())));
    let result = poll_until_gone(&handle, POLL_INTERVAL, Duration::from_millis(2), fetch).await;
    assert!(matches!(
        result,
        Err(ScalewayBackendError::ResidualResource { .. })
    ));
}

/// Covers successful and timed-out SSH probes against loopback listener states.
#[rstest]
#[case::listening(true)]
#[case::closed(false)]
#[tokio::test(start_paused = true)]
async fn wait_for_ssh_ready_matches_listener_state(
    handle: InstanceHandle,
    #[case] port_listens: bool,
) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("test TCP listener should bind to a loopback port");
    let addr = listener
        .local_addr()
        .expect("test TCP listener should expose its local address");
    let accept_task = if port_listens {
        Some(tokio::spawn(async move { listener.accept().await }))
    } else {
        drop(listener);
        None
    };

    let backend = ScalewayBackend {
        instance_api_base: String::from("http://127.0.0.1:9/instance/v1"),
        block_api_base: String::from("http://127.0.0.1:9/block/v1"),
        config: super::dummy_config(),
        test_run_id: None,
        ssh_port: DEFAULT_SSH_PORT,
        poll_interval: Duration::from_millis(1),
        wait_timeout: Duration::from_millis(50),
        absolute_wait_deadline: None,
        http_client: super::super::default_http_client(),
        lifecycle_sink: None,
        run_identity: None,
        control: None,
        enforce_work_deadline: true,
    };

    let networking = InstanceNetworking {
        public_ip: addr.ip(),
        ssh_port: addr.port(),
    };
    let started = tokio::time::Instant::now();
    let result = backend.wait_for_ssh_ready(&handle, &networking).await;

    if port_listens {
        assert!(
            matches!(&result, Ok(())),
            "expected success while the loopback port listens: {result:?}"
        );
        let listener_task = accept_task.expect("listening case should retain its accept task");
        let accepted = tokio::time::timeout(Duration::from_millis(100), listener_task)
            .await
            .expect("listener should accept within the bounded test deadline")
            .expect("listener task should not panic")
            .expect("readiness probe should connect to the listening port");
        let (accepted_stream, _peer_address) = accepted;
        assert_eq!(
            accepted_stream
                .local_addr()
                .expect("accepted stream should expose its local address"),
            addr
        );
    } else {
        assert!(started.elapsed() >= backend.wait_timeout);
        assert!(
            matches!(
                &result,
                Err(ScalewayBackendError::Timeout { action, instance_id })
                    if action == "wait_for_ssh_ready" && instance_id == &handle.id
            ),
            "expected the SSH readiness timeout for {}: {result:?}",
            handle.id
        );
    }
}
