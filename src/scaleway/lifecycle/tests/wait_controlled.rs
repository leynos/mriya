//! Controlled readiness waits against the loopback provider fakes.
//!
//! The controlled wait polls provider state and then connects to the SSH
//! port, returning a typed [`ReadinessWait`] instead of dropping its future.
//! These cases cover ready, stopped, budget-expired, missing-address, and
//! provider-error outcomes without real credentials.

use std::{collections::BTreeMap, sync::Arc, time::Duration};

use anyhow::{Context, Result};
use rstest::rstest;
use tokio::net::TcpListener;

use super::{
    backend_fixture,
    fake_api::{FakeApi, FakeServer},
    http_stub::{Reply, StubApi},
};
use crate::{
    backend::{InstanceHandle, InstanceNetworking, ReadinessWait},
    run_control::{RunControl, StopReason},
    scaleway::ScalewayBackend,
};

/// Returns a successful provider list with no servers.
fn empty_list() -> Reply { Reply::new(200, String::from("{\"servers\":[]}")) }

/// Builds a server listing reply with `state` and optional legacy public IP.
fn listing(state: &str, address: Option<&str>) -> Reply {
    let public_ip = address.map_or_else(
        || String::from("null"),
        |address| format!("{{\"id\":\"ip-1\",\"address\":\"{address}\",\"dynamic\":true}}"),
    );
    Reply::new(
        200,
        format!(
            "{{\"servers\":[{{\"id\":\"id\",\"zone\":\"zone\",\"project\":\"proj\",\
             \"state\":\"{state}\",\"allowed_actions\":[],\"public_ip\":{public_ip}}}]}}"
        ),
    )
}

/// Builds a backend pointed at the fake API bases.
fn backend_for(api: &FakeApi) -> ScalewayBackend {
    let mut backend = backend_fixture();
    backend.instance_api_base = String::from(api.instance_base());
    backend.block_api_base = String::from(api.block_base());
    backend
}

/// Builds a backend pointed at a scripted HTTP stub.
fn backend_for_stub(stub: &StubApi) -> ScalewayBackend {
    let mut backend = backend_fixture();
    backend.instance_api_base.clone_from(&stub.base_url);
    backend.block_api_base.clone_from(&stub.block_base_url);
    backend
}

/// Seeds one server in the fake provider.
fn seed_server(api: &FakeApi, state: &str) {
    let mut locked = api.lock();
    locked.servers.insert(
        String::from("id"),
        FakeServer {
            id: String::from("id"),
            zone: String::from("zone"),
            project: String::from("proj"),
            state: state.to_owned(),
            tags: Vec::new(),
            volumes: BTreeMap::new(),
            ips: Vec::new(),
        },
    );
}

/// Returns a handle matching the seeded server.
fn seeded_handle() -> InstanceHandle {
    InstanceHandle {
        id: String::from("id"),
        zone: String::from("zone"),
        boot_volume: None,
    }
}

/// Running instance with a reachable loopback SSH port reports readiness.
#[rstest]
#[tokio::test]
async fn a_running_server_with_a_listening_port_is_ready() -> Result<()> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let address = listener.local_addr()?;
    let stub = StubApi::start(vec![listing("running", Some("127.0.0.1")), empty_list()]).await?;
    let mut backend = backend_for_stub(&stub);
    backend.ssh_port = address.port();
    let control = RunControl::new();

    let outcome = backend
        .wait_for_ready_controlled(&seeded_handle(), Duration::from_secs(2), &control)
        .await?;

    let expected = InstanceNetworking {
        public_ip: address.ip(),
        ssh_port: address.port(),
    };
    assert_eq!(
        outcome,
        ReadinessWait::Ready(expected),
        "the running address must be returned"
    );
    let accepted = tokio::time::timeout(Duration::from_secs(2), listener.accept()).await??;
    drop(accepted);
    let requests = stub.finish().await?;
    assert_eq!(requests.len(), 2, "one listing and its terminating page");
    Ok(())
}

/// A stop recorded before polling returns immediately without a request.
#[rstest]
#[tokio::test]
async fn a_stop_before_polling_returns_stopped() -> Result<()> {
    let api = FakeApi::start().await?;
    seed_server(&api, "starting");
    let backend = backend_for(&api);
    let control = RunControl::new();
    let _recorded = control.request_stop(StopReason::Terminated);

    let outcome = backend
        .wait_for_ready_controlled(&seeded_handle(), Duration::from_secs(2), &control)
        .await?;

    assert_eq!(outcome, ReadinessWait::Stopped(StopReason::Terminated));
    Ok(())
}

/// A stop recorded while a poll is in flight ends the pause with that reason.
#[rstest]
#[tokio::test]
async fn a_stop_during_a_poll_pause_returns_stopped() -> Result<()> {
    let control = RunControl::new();
    let observer_control = control.clone();
    let observer = Arc::new(move |_request: &str| {
        let _recorded = observer_control.request_stop(StopReason::Interrupted);
    });
    let stub = StubApi::start_observed(
        vec![listing("starting", None), empty_list()],
        Some(observer),
    )
    .await?;
    let mut backend = backend_for_stub(&stub);
    backend.wait_timeout = Duration::from_secs(2);

    let outcome = backend
        .wait_for_ready_controlled(&seeded_handle(), Duration::from_secs(2), &control)
        .await?;
    stub.shutdown().await;

    assert_eq!(outcome, ReadinessWait::Stopped(StopReason::Interrupted));
    Ok(())
}

/// A provider read that fails after a stop reports the stop, not the error.
#[rstest]
#[tokio::test]
async fn a_failed_fetch_after_a_stop_returns_stopped() -> Result<()> {
    let control = RunControl::new();
    let observer_control = control.clone();
    let observer = Arc::new(move |_request: &str| {
        let _recorded = observer_control.request_stop(StopReason::Terminated);
    });
    let stub = StubApi::start_observed(
        vec![Reply::new(500, String::from("{\"message\":\"broken\"}"))],
        Some(observer),
    )
    .await?;
    let backend = backend_for_stub(&stub);

    let outcome = backend
        .wait_for_ready_controlled(&seeded_handle(), Duration::from_secs(2), &control)
        .await?;
    stub.shutdown().await;

    assert_eq!(outcome, ReadinessWait::Stopped(StopReason::Terminated));
    Ok(())
}

/// A provider read that fails with no stop surfaces the provider error.
#[rstest]
#[tokio::test]
async fn a_provider_error_without_a_stop_is_returned() -> Result<()> {
    let stub = StubApi::start(vec![Reply::new(
        500,
        String::from("{\"message\":\"broken\"}"),
    )])
    .await?;
    let backend = backend_for_stub(&stub);
    let control = RunControl::new();

    let error = backend
        .wait_for_ready_controlled(&seeded_handle(), Duration::from_secs(2), &control)
        .await
        .expect_err("a provider error must not become readiness");

    assert!(
        matches!(
            error,
            crate::scaleway::ScalewayBackendError::Provider { .. }
        ),
        "{error:?}"
    );
    stub.shutdown().await;
    Ok(())
}

/// A running instance that never exposes an address reports a missing IP.
#[rstest]
#[tokio::test]
async fn a_running_server_without_an_address_reports_missing_ip() -> Result<()> {
    let api = FakeApi::start().await?;
    seed_server(&api, "running");
    let backend = backend_for(&api);
    let control = RunControl::new();

    let error = backend
        .wait_for_ready_controlled(&seeded_handle(), Duration::from_millis(30), &control)
        .await
        .expect_err("a running instance without an address cannot be ready");

    assert!(
        matches!(
            error,
            crate::scaleway::ScalewayBackendError::MissingPublicIp { ref instance_id }
                if instance_id == "id"
        ),
        "{error:?}"
    );
    Ok(())
}

/// An instance that never reaches running exhausts its budget as a timeout.
#[rstest]
#[tokio::test]
async fn a_server_that_never_runs_times_out() -> Result<()> {
    let api = FakeApi::start().await?;
    seed_server(&api, "starting");
    let backend = backend_for(&api);
    let control = RunControl::new();

    let outcome = backend
        .wait_for_ready_controlled(&seeded_handle(), Duration::from_millis(30), &control)
        .await?;

    assert_eq!(outcome, ReadinessWait::TimedOut);
    Ok(())
}

/// A run deadline shorter than the phase budget bounds the wait.
#[rstest]
#[tokio::test]
async fn the_run_deadline_bounds_networking_polling() -> Result<()> {
    let api = FakeApi::start().await?;
    seed_server(&api, "starting");
    let backend = backend_for(&api);
    let deadline = std::time::Instant::now() + Duration::from_millis(30);
    let control = RunControl::with_deadline(deadline);

    let outcome = backend
        .wait_for_ready_controlled(&seeded_handle(), Duration::from_secs(5), &control)
        .await?;

    assert_eq!(
        outcome,
        ReadinessWait::Stopped(StopReason::TimedOut),
        "the earlier run deadline must stop the wait with the run timeout"
    );
    Ok(())
}

/// A closed SSH port exhausts the readiness budget as a timeout.
#[rstest]
#[tokio::test]
async fn a_closed_ssh_port_times_out() -> Result<()> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let address = listener.local_addr()?;
    drop(listener);
    let stub = StubApi::start(vec![listing("running", Some("127.0.0.1")), empty_list()]).await?;
    let mut backend = backend_for_stub(&stub);
    backend.ssh_port = address.port();
    backend.poll_interval = Duration::from_millis(5);
    let control = RunControl::new();

    let outcome = backend
        .wait_for_ready_controlled(&seeded_handle(), Duration::from_millis(30), &control)
        .await?;

    assert_eq!(outcome, ReadinessWait::TimedOut);
    Ok(())
}

/// A stop recorded while the TCP port is still closed reports the stop.
#[rstest]
#[tokio::test]
async fn a_stop_while_connecting_reports_stopped() -> Result<()> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let address = listener.local_addr()?;
    drop(listener);
    let stub = StubApi::start(vec![listing("running", Some("127.0.0.1")), empty_list()]).await?;
    let mut backend = backend_for_stub(&stub);
    backend.ssh_port = address.port();
    backend.poll_interval = Duration::from_millis(5);
    let control = RunControl::new();
    let stop_control = control.clone();
    let stopper = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(15)).await;
        let _recorded = stop_control.request_stop(StopReason::Terminated);
    });

    let outcome = backend
        .wait_for_ready_controlled(&seeded_handle(), Duration::from_secs(5), &control)
        .await?;
    stopper.await.context("stopper task must finish")?;

    assert_eq!(outcome, ReadinessWait::Stopped(StopReason::Terminated));
    Ok(())
}
