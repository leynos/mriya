//! Production sweep against a provider that rejects deleting running servers.
//!
//! The sweep must power a running expired server off and confirm it is stopped
//! before deleting it, while still preserving the user-owned cache volume.

use std::{
    collections::BTreeMap,
    time::{Duration, UNIX_EPOCH},
};

use anyhow::Result;
use rstest::rstest;
use uuid::Uuid;

use super::{
    backend_fixture,
    fake_api::{FakeApi, FakeIp, FakeServer, FakeVolume},
};
use crate::scaleway::{ExpirySweepScope, RunIdentity, ScalewayBackend, sweep_expired_runs};

/// Standard observation time well after the test expiry and grace.
const NOW: u64 = 2_000;

/// Builds an expired production identity.
fn expired_identity() -> RunIdentity {
    RunIdentity::with_run_id(Uuid::from_u128(11), UNIX_EPOCH + Duration::from_secs(100))
        .expect("the test expiry is representable")
}

/// Builds one volume attached to `server`.
fn volume(id: &str, volume_type: &str, server: &str) -> FakeVolume {
    FakeVolume {
        id: id.to_owned(),
        zone: String::from("zone"),
        volume_type: volume_type.to_owned(),
        size: 20_000_000_000,
        attached_to: Some(server.to_owned()),
        tags: Vec::new(),
        project: String::from("proj"),
    }
}

/// A running expired run is stopped and verified before deletion succeeds.
#[rstest]
#[tokio::test]
async fn a_running_expired_server_is_stopped_before_delete() -> Result<()> {
    let api = FakeApi::start().await?;
    api.configure(|knobs| knobs.delete_requires_stopped = true);
    let identity = expired_identity();
    let root = volume("srv-run-root", "l_ssd", "srv-run");
    let cache = volume("srv-run-cache", "l_ssd", "srv-run");
    let ip = FakeIp {
        id: String::from("srv-run-ip"),
        address: String::from("192.0.2.11"),
        dynamic: true,
        tags: Vec::new(),
        project: String::from("proj"),
        zone: String::from("zone"),
    };
    {
        let mut locked = api.lock();
        locked
            .instance_volumes
            .insert(root.id.clone(), root.clone());
        locked
            .instance_volumes
            .insert(cache.id.clone(), cache.clone());
        locked.ips.insert(ip.id.clone(), ip.clone());
        locked.servers.insert(
            String::from("srv-run"),
            FakeServer {
                id: String::from("srv-run"),
                zone: String::from("zone"),
                project: String::from("proj"),
                state: String::from("running"),
                tags: identity.tags(),
                volumes: BTreeMap::from([(String::from("0"), root), (String::from("1"), cache)]),
                ips: vec![ip],
            },
        );
    }
    let mut backend: ScalewayBackend = backend_fixture();
    backend.instance_api_base = String::from(api.instance_base());
    backend.block_api_base = String::from(api.block_base());
    let scope = ExpirySweepScope {
        project_id: String::from("proj"),
        zones: vec![String::from("zone")],
    };

    let report = sweep_expired_runs(&backend, &scope, NOW).await;

    assert!(report.is_clean(), "{report:?}");
    assert!(api.server_ids().is_empty(), "the server must be gone");
    assert_eq!(
        api.volume_ids(),
        vec![String::from("srv-run-cache")],
        "the cache must survive detached"
    );
    assert!(!api.is_attached("srv-run-cache"));
    let requests = api.lock().requests.clone();
    let action = requests
        .iter()
        .position(|line| line.contains("/servers/srv-run/action"))
        .expect("cleanup must power the running server off");
    let delete = requests
        .iter()
        .position(|line| line.starts_with("DELETE ") && line.ends_with("/servers/srv-run"))
        .expect("cleanup must delete the server");
    assert!(
        action < delete,
        "power-off must precede delete: {requests:?}"
    );
    Ok(())
}
