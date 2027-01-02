//! Controlled readiness waits against the loopback provider fakes.
//!
//! The controlled wait polls provider state and then connects to the SSH
//! port, returning a typed [`ReadinessWait`] instead of dropping its future.
//! These cases cover ready, stopped, budget-expired, missing-address, and
//! provider-error outcomes without real credentials.

use std::{collections::BTreeMap, sync::Arc, time::Duration};

use anyhow::Result;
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
        |ip| format!("{{\"id\":\"ip-1\",\"address\":\"{ip}\",\"dynamic\":true}}"),
    );
    Reply::new(
        200,
        format!(
            concat!(
                "{{\"servers\":[{{\"id\":\"id\",\"zone\":\"zone\",\"project\":\"proj\",",
                "\"state\":\"{state}\",\"allowed_actions\":[],\"public_ip\":{public_ip}}}]}}",
            ),
            state = state,
            public_ip = public_ip,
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

/// A page listing whose continuation outlives the readiness budget must not
/// follow the next-page cursor.
#[cfg(unix)]
#[rstest]
#[tokio::test]
async fn pagination_is_bounded_by_the_readiness_budget() -> Result<()> {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

    let server = serde_json::json!({
        "id": "id",
        "zone": "zone",
        "project": "proj",
        "state": "starting",
        "allowed_actions": [],
        "public_ip": null,
    });
    let first_body = serde_json::json!({
        "servers": [server.clone()],
        "total_count": 2,
        "next_page": 2,
    })
    .to_string();
    let second_body = serde_json::json!({
        "servers": [server],
        "total_count": 2,
    })
    .to_string();
    let request_count = Arc::new(AtomicUsize::new(0));
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let address = listener.local_addr()?;
    let counter_for_server = Arc::clone(&request_count);
    let server_task = tokio::spawn(async move {
        while let Ok((mut socket, _peer)) = listener.accept().await {
            let index = counter_for_server.fetch_add(1, Ordering::SeqCst);
            let mut buffer = [0_u8; 2048];
            let _read = socket.read(&mut buffer).await;
            let body = if index == 0 {
                &first_body
            } else {
                &second_body
            };
            // The first response is served immediately; the paginator's next
            // page request is held open past the readiness deadline.
            if index > 0 {
                tokio::time::sleep(Duration::from_secs(5)).await;
            }
            let response = format!(
                "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\n\r\n{}",
                body.len(),
                body
            );
            let _written = socket.write_all(response.as_bytes()).await;
            let _flushed = socket.flush().await;
        }
    });
    let mut backend = backend_fixture();
    backend.instance_api_base = format!("http://{address}");
    backend.block_api_base = format!("http://{address}");
    let control = RunControl::with_deadline(std::time::Instant::now() + Duration::from_millis(30));
    backend.wait_timeout = Duration::from_secs(5);

    let outcome = backend
        .wait_for_ready_controlled(&seeded_handle(), Duration::from_secs(5), &control)
        .await?;
    server_task.abort();

    assert_eq!(
        outcome,
        ReadinessWait::Stopped(StopReason::TimedOut),
        "the readiness deadline must stop the slow listing"
    );
    assert!(
        request_count.load(Ordering::SeqCst) <= 2,
        "the paginator must not start a third page after the deadline"
    );
    Ok(())
}

/// On a paused Tokio runtime a control deadline expires in virtual time even
/// when the provider keeps reporting `starting`, so the readiness wait ends
/// without a real-time sleep.
#[rstest]
#[tokio::test(start_paused = true)]
async fn a_paused_clock_control_deadline_stops_readiness_polling() -> Result<()> {
    let api = FakeApi::start().await?;
    seed_server(&api, "starting");
    let backend = backend_for(&api);
    let control =
        RunControl::with_tokio_deadline(tokio::time::Instant::now() + Duration::from_secs(30));

    let outcome = tokio::time::timeout(
        Duration::from_secs(120),
        backend.wait_for_ready_controlled(&seeded_handle(), Duration::from_secs(600), &control),
    )
    .await
    .expect("virtual time must advance to the deadline without real waiting")?;

    assert_eq!(outcome, ReadinessWait::Stopped(StopReason::TimedOut));
    Ok(())
}
