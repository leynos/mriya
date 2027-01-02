//! Tests for Block Storage reads, lists, presence, deletion, and idle waits.
//!
//! The Block Storage API is a separate surface from the Instances API, so
//! these cases drive it through the loopback provider and assert the requests
//! and decoded state rather than exercising it only through a live project.

use std::collections::BTreeMap;

use anyhow::Result;
use rstest::rstest;

use super::{
    backend_fixture,
    fake_api::{FakeApi, FakeServer, FakeVolume},
};
use crate::{
    backend::{Backend, InstanceHandle},
    ownership::ResourceRef,
    scaleway::{ScalewayBackend, ScalewayBackendError, lifecycle::ListQuery},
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

    /// Inserts a Block Storage volume attached to `server`.
    fn insert(&self, id: &str, attached_to: Option<&str>) {
        self.api.lock().block_volumes.insert(
            id.to_owned(),
            FakeVolume {
                id: id.to_owned(),
                zone: String::from("zone"),
                volume_type: String::from("sbs_volume"),
                size: 20_000_000_000,
                attached_to: attached_to.map(str::to_owned),
                tags: Vec::new(),
                project: String::new(),
            },
        );
    }

    /// Inserts a stopped server with an `l_ssd` root and `cache` at index 1.
    fn insert_server_with_cache(&self, server_id: &str, cache: &str) {
        let root = FakeVolume {
            id: String::from("vol-root"),
            zone: String::from("zone"),
            volume_type: String::from("l_ssd"),
            size: 20_000_000_000,
            attached_to: Some(server_id.to_owned()),
            tags: Vec::new(),
            project: String::new(),
        };
        let cache_volume = FakeVolume {
            id: cache.to_owned(),
            zone: String::from("zone"),
            volume_type: String::from("b_ssd"),
            size: 20_000_000_000,
            attached_to: Some(server_id.to_owned()),
            tags: Vec::new(),
            project: String::new(),
        };
        let volumes = BTreeMap::from([
            (String::from("0"), root.clone()),
            (String::from("1"), cache_volume.clone()),
        ]);
        let mut state = self.api.lock();
        state.instance_volumes.insert(root.id.clone(), root);
        state
            .instance_volumes
            .insert(cache_volume.id.clone(), cache_volume);
        state.servers.insert(
            server_id.to_owned(),
            FakeServer {
                id: server_id.to_owned(),
                zone: String::from("zone"),
                project: String::from("proj"),
                state: String::from("stopped"),
                tags: Vec::new(),
                volumes,
                ips: Vec::new(),
            },
        );
    }
}

/// The handle naming the fake server under test.
fn server_handle() -> InstanceHandle {
    InstanceHandle {
        id: String::from("srv-1"),
        zone: String::from("zone"),
        boot_volume: None,
    }
}

#[rstest]
#[tokio::test]
async fn get_block_volume_reads_the_top_level_object() -> Result<()> {
    let harness = Harness::new().await?;
    harness.insert("sbs-1", None);
    let resource = ResourceRef::block_volume("sbs-1", "zone");

    let volume = harness.backend.get_block_volume(&resource).await?;

    assert_eq!(volume.id, "sbs-1");
    assert_eq!(volume.zone, "zone");
    assert!(!volume.is_in_use());
    assert!(
        harness
            .api
            .lock()
            .requests
            .iter()
            .any(|request| request == "GET /block/v1/zones/zone/volumes/sbs-1")
    );
    Ok(())
}

/// A Block Storage call that can be made against a missing volume.
#[derive(Clone, Copy, Debug)]
enum MissingCall {
    /// Read the volume.
    Get,
    /// Delete the volume.
    Delete,
}

#[rstest]
#[case::get(MissingCall::Get)]
#[case::delete(MissingCall::Delete)]
#[tokio::test]
async fn a_missing_block_volume_reports_not_found(#[case] call: MissingCall) -> Result<()> {
    let harness = Harness::new().await?;
    let resource = ResourceRef::block_volume("absent", "zone");

    let error = match call {
        MissingCall::Get => harness
            .backend
            .get_block_volume(&resource)
            .await
            .expect_err("a missing volume must fail"),
        MissingCall::Delete => harness
            .backend
            .delete_block_volume(&resource)
            .await
            .expect_err("a missing volume cannot be deleted"),
    };
    assert!(
        matches!(error, ScalewayBackendError::NotFound { .. }),
        "{error:?}"
    );
    Ok(())
}

#[rstest]
#[case::detached(None, false)]
#[case::in_use(Some("srv-1"), true)]
#[tokio::test]
async fn block_volume_presence_reports_the_status(
    #[case] attached_to: Option<&str>,
    #[case] expect_in_use: bool,
) -> Result<()> {
    let harness = Harness::new().await?;
    harness.insert("sbs-1", attached_to);
    let resource = ResourceRef::block_volume("sbs-1", "zone");

    let presence = harness
        .backend
        .block_volume_presence(&resource, "proj")
        .await?;
    let crate::scaleway::lifecycle::models::Presence::Present(volume) = presence else {
        anyhow::bail!("the volume must be present");
    };
    assert_eq!(volume.is_in_use(), expect_in_use);
    Ok(())
}

#[rstest]
#[tokio::test]
async fn absence_is_confirmed_by_an_empty_listing() -> Result<()> {
    let harness = Harness::new().await?;
    let resource = ResourceRef::block_volume("absent", "zone");

    let presence = harness
        .backend
        .block_volume_presence(&resource, "proj")
        .await?;
    assert!(presence.is_absent());
    let requests = harness.api.lock().requests.clone();
    assert!(
        requests
            .iter()
            .any(|request| request == "GET /block/v1/zones/zone/volumes"),
        "{requests:?}"
    );
    Ok(())
}

#[rstest]
#[tokio::test]
async fn list_block_volumes_paginates_and_filters() -> Result<()> {
    let harness = Harness::new().await?;
    harness.insert("sbs-a", None);
    harness.insert("sbs-b", None);
    harness.api.configure(|knobs| knobs.page_size = 1);
    let query = ListQuery {
        zone: "zone",
        project_id: "proj",
        tag: None,
    };

    let volumes = harness.backend.list_block_volumes(query).await?;

    assert_eq!(volumes.len(), 2, "both pages must be collected");
    Ok(())
}

#[rstest]
#[tokio::test]
async fn delete_block_volume_removes_it() -> Result<()> {
    let harness = Harness::new().await?;
    harness.insert("sbs-1", None);
    let resource = ResourceRef::block_volume("sbs-1", "zone");

    harness.backend.delete_block_volume(&resource).await?;

    assert!(harness.api.lock().block_volumes.is_empty());
    let presence = harness
        .backend
        .block_volume_presence(&resource, "proj")
        .await?;
    assert!(presence.is_absent());
    Ok(())
}

#[rstest]
#[case::detached("sbs-1", true)]
#[case::missing("absent", false)]
#[tokio::test]
async fn waiting_for_an_idle_volume_returns_immediately(
    #[case] volume_id: &str,
    #[case] present: bool,
) -> Result<()> {
    let harness = Harness::new().await?;
    if present {
        harness.insert(volume_id, None);
    }
    let resource = ResourceRef::block_volume(volume_id, "zone");

    harness
        .backend
        .wait_for_block_volume_idle(&resource)
        .await?;
    Ok(())
}

#[rstest]
#[tokio::test]
async fn a_contradicting_zone_is_rejected() -> Result<()> {
    let harness = Harness::new().await?;
    harness.insert("sbs-1", None);
    let resource = ResourceRef::block_volume("sbs-1", "other-zone");

    let error = harness
        .backend
        .block_volume_presence(&resource, "proj")
        .await
        .expect_err("a contradicting zone must be an error");
    assert!(
        matches!(error, ScalewayBackendError::Provider { .. }),
        "{error:?}"
    );
    Ok(())
}

/// Scenario: a server is deleted while its cache is still attached.
///
/// Invariant: the provider deletes attached volumes with the server, so a
/// skipped detach loses the cache. This is what makes the cleanup detach step
/// load-bearing rather than decorative.
#[rstest]
#[tokio::test]
async fn deleting_a_server_without_detaching_loses_the_cache() -> Result<()> {
    let harness = Harness::new().await?;
    harness.insert_server_with_cache("srv-1", "vol-cache");

    harness
        .backend
        .destroy(server_handle())
        .await
        .expect("the fake provider accepts the delete");

    assert!(
        harness.api.lock().instance_volumes.is_empty(),
        "the attached cache must be deleted with its server"
    );
    Ok(())
}

/// Scenario: the cache is detached before the server is deleted.
///
/// Invariant: a completed detach leaves the cache available, so the server
/// delete preserves it. Together with the skipped-detach case this proves the
/// fake models the provider rather than always preserving attachments.
#[rstest]
#[tokio::test]
async fn detaching_before_the_delete_preserves_the_cache() -> Result<()> {
    let harness = Harness::new().await?;
    harness.insert_server_with_cache("srv-1", "vol-cache");

    harness
        .backend
        .detach_volume(&server_handle(), "vol-cache", "proj")
        .await
        .expect("the fake provider accepts the detach");
    harness
        .backend
        .destroy(server_handle())
        .await
        .expect("the fake provider accepts the delete");

    let state = harness.api.lock();
    let cache = state
        .instance_volumes
        .get("vol-cache")
        .expect("a detached cache must survive the server delete");
    assert_eq!(cache.attached_to, None, "the cache must remain detached");
    Ok(())
}
