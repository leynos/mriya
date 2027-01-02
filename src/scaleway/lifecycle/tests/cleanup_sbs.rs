//! Detaching a retained cache from an SBS-rooted server.
//!
//! The fake provider keeps SBS volumes in the Block Storage namespace, so the
//! PATCH that preserves the cache must resolve the SBS root from that map as
//! well as from the Instances map.

use std::collections::BTreeMap;

use anyhow::Result;

use super::{
    backend_fixture,
    fake_api::{FakeApi, FakeServer, FakeVolume},
    test_ledger,
};
use crate::{
    backend::Backend,
    ownership::{Disposition, ResourceRef},
    scaleway::ScalewayBackend,
};

/// A fake provider and a backend pointed at it.
struct Harness {
    /// The fake provider.
    api: FakeApi,
    /// The backend under test.
    backend: ScalewayBackend,
}

impl Harness {
    /// Starts the fake and rewires the backend.
    async fn new() -> Result<Self> {
        let api = FakeApi::start().await?;
        let mut backend = backend_fixture();
        backend.instance_api_base = String::from(api.instance_base());
        backend.block_api_base = String::from(api.block_base());
        Ok(Self { api, backend })
    }
}

/// Scenario: an SBS-rooted server carries a retained Block Storage cache.
///
/// Invariant: the detach PATCH resolves the SBS root from the Block Storage
/// map, so cleanup detaches and preserves the cache instead of deleting it
/// with the server.
#[tokio::test]
async fn an_sbs_root_detach_resolves_block_storage_volumes() {
    let harness = Harness::new().await.expect("the fake provider must start");
    seed_sbs_server(&harness);
    let ledger = test_ledger();
    ledger
        .record(ResourceRef::server("srv-1", "zone"), Disposition::Owned)
        .expect("the in-memory ledger persists");
    ledger
        .record(
            ResourceRef::block_volume("vol-root", "zone"),
            Disposition::Owned,
        )
        .expect("the in-memory ledger persists");
    ledger
        .record(
            ResourceRef::block_volume("vol-cache", "zone"),
            Disposition::Retained,
        )
        .expect("the in-memory ledger persists");

    let report = harness.backend.cleanup(&ledger).await.expect("cleanup");

    assert_eq!(harness.api.server_ids(), Vec::<String>::new());
    assert_eq!(
        harness.api.block_volume_ids(),
        vec![String::from("vol-cache")]
    );
    assert_eq!(harness.api.volume_ids(), Vec::<String>::new());
    assert_eq!(harness.api.ip_ids(), Vec::<String>::new());
    // The server is gone, so this must consult the surviving cache's own
    // attachment field. A stale `attached_to` left in the Block Storage store
    // would otherwise read as detached and hide a leaked attachment; the
    // helper reads both stores, which is what makes this assert provider-side
    // detachment rather than repeat the server-deletion check above.
    assert!(
        !harness.api.is_attached("vol-cache"),
        "the retained cache must be detached"
    );
    assert_eq!(report.preserved_ids(), vec!["vol-cache"]);
}

/// Scenario: deleting a server leaves its attached SBS root behind.
///
/// Invariant: cleanup deletes the recorded root only after the server delete,
/// so a root that survives the provider's server deletion does not leak.
#[tokio::test]
async fn an_sbs_root_survives_server_delete_until_cleanup_removes_it() {
    let harness = Harness::new().await.expect("the fake provider must start");
    harness
        .api
        .configure(|knobs| knobs.block_volume_survives_server_delete = true);
    seed_sbs_server(&harness);
    let ledger = test_ledger();
    ledger
        .record(ResourceRef::server("srv-1", "zone"), Disposition::Owned)
        .expect("the in-memory ledger persists");
    ledger
        .record(
            ResourceRef::block_volume("vol-root", "zone"),
            Disposition::Owned,
        )
        .expect("the in-memory ledger persists");
    ledger
        .record(
            ResourceRef::block_volume("vol-cache", "zone"),
            Disposition::Retained,
        )
        .expect("the in-memory ledger persists");

    let report = harness.backend.cleanup(&ledger).await.expect("cleanup");

    assert_eq!(harness.api.server_ids(), Vec::<String>::new());
    assert_eq!(
        harness.api.block_volume_ids(),
        vec![String::from("vol-cache")],
        "the recorded root is removed while the retained cache remains"
    );
    assert!(
        report
            .removed
            .contains(&ResourceRef::block_volume("vol-root", "zone")),
        "the surviving root must be reported as removed"
    );
    let requests = harness.api.lock().requests.clone();
    let server_delete = requests
        .iter()
        .position(|request| request.starts_with("DELETE /instance/v1/zones/zone/servers/srv-1"))
        .expect("the server must be deleted");
    let root_delete = requests
        .iter()
        .position(|request| request.starts_with("DELETE /block/v1/zones/zone/volumes/vol-root"))
        .expect("the surviving SBS root must be deleted");
    assert!(
        server_delete < root_delete,
        "the root is deleted after the server: {requests:?}"
    );
}

/// Seeds an SBS-rooted stopped server with an attached Block Storage cache.
fn seed_sbs_server(harness: &Harness) {
    let root = FakeVolume {
        id: String::from("vol-root"),
        zone: String::from("zone"),
        volume_type: String::from("sbs_volume"),
        size: 20_000_000_000,
        attached_to: Some(String::from("srv-1")),
        tags: Vec::new(),
        project: String::new(),
    };
    let cache = FakeVolume {
        id: String::from("vol-cache"),
        zone: String::from("zone"),
        volume_type: String::from("sbs_volume"),
        size: 20_000_000_000,
        attached_to: Some(String::from("srv-1")),
        tags: Vec::new(),
        project: String::new(),
    };
    let mut state = harness.api.lock();
    state.block_volumes.insert(root.id.clone(), root.clone());
    state.block_volumes.insert(cache.id.clone(), cache.clone());
    state.servers.insert(
        String::from("srv-1"),
        FakeServer {
            id: String::from("srv-1"),
            zone: String::from("zone"),
            project: String::from("proj"),
            state: String::from("stopped"),
            tags: Vec::new(),
            volumes: BTreeMap::from([(String::from("0"), root), (String::from("1"), cache)]),
            ips: Vec::new(),
        },
    );
}
