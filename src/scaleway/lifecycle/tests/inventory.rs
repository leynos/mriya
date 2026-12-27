//! Tests for the provider inventory used by live residue checks.

use anyhow::Result;
use rstest::rstest;

use super::{
    backend_fixture,
    fake_api::{FakeApi, FakeIp, FakeServer, FakeVolume},
};
use crate::{ScalewayBackend, ownership::AllocationScope};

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

#[rstest]
#[tokio::test]
async fn an_empty_project_has_an_empty_inventory() -> Result<()> {
    let harness = Harness::new().await?;
    let scope = AllocationScope::new("zone", "proj");

    let inventory = harness.backend.inventory(&scope).await?;

    assert!(inventory.is_empty());
    assert_eq!(inventory.len(), 0);
    Ok(())
}

#[rstest]
#[tokio::test]
async fn the_inventory_names_every_resource_family() -> Result<()> {
    let harness = Harness::new().await?;
    {
        let mut state = harness.api.lock();
        state.servers.insert(
            String::from("srv-1"),
            FakeServer {
                id: String::from("srv-1"),
                zone: String::from("zone"),
                project: String::from("proj"),
                state: String::from("running"),
                tags: Vec::new(),
                volumes: std::collections::BTreeMap::new(),
                ips: vec![FakeIp {
                    id: String::from("ip-1"),
                    address: String::from("127.0.0.1"),
                    dynamic: true,
                    tags: Vec::new(),
                    project: String::new(),
                    zone: String::new(),
                }],
            },
        );
        state.instance_volumes.insert(
            String::from("vol-1"),
            FakeVolume {
                id: String::from("vol-1"),
                zone: String::from("zone"),
                volume_type: String::from("b_ssd"),
                size: 20_000_000_000,
                attached_to: None,
                tags: Vec::new(),
                project: String::new(),
            },
        );
        state.ips.insert(
            String::from("ip-1"),
            FakeIp {
                id: String::from("ip-1"),
                address: String::from("127.0.0.1"),
                dynamic: true,
                tags: Vec::new(),
                project: String::new(),
                zone: String::new(),
            },
        );
        state.block_volumes.insert(
            String::from("sbs-1"),
            FakeVolume {
                id: String::from("sbs-1"),
                zone: String::from("zone"),
                volume_type: String::from("sbs_volume"),
                size: 20_000_000_000,
                attached_to: None,
                tags: Vec::new(),
                project: String::new(),
            },
        );
    }
    let scope = AllocationScope::new("zone", "proj");

    let inventory = harness.backend.inventory(&scope).await?;

    assert_eq!(inventory.len(), 4, "{inventory:?}");
    assert_eq!(inventory.all().len(), 4, "every family must be listed once");
    let ids = inventory
        .all()
        .iter()
        .map(|resource| resource.id().to_owned())
        .collect::<Vec<_>>();
    assert!(ids.contains(&String::from("srv-1")), "{ids:?}");
    assert!(ids.contains(&String::from("vol-1")), "{ids:?}");
    assert!(ids.contains(&String::from("sbs-1")), "{ids:?}");
    assert!(ids.contains(&String::from("ip-1")), "{ids:?}");
    Ok(())
}
