//! Tests for Block Storage reads, lists, presence, deletion, and idle waits.
//!
//! The Block Storage API is a separate surface from the Instances API, so
//! these cases drive it through the loopback provider and assert the requests
//! and decoded state rather than exercising it only through a live project.

use anyhow::Result;
use rstest::rstest;

use super::{
    backend_fixture,
    fake_api::{FakeApi, FakeVolume},
};
use crate::{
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
                attached_to: attached_to.map(str::to_owned),
            },
        );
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
#[rstest]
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
