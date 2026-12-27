//! Regression for an attachment PATCH that commits after cleanup's last read.
//!
//! A provider may accept a cache attachment PATCH yet answer it ambiguously,
//! committing it only after cleanup has read the server. These cases drive the
//! production attachment and cleanup paths against the stateful fake so the
//! late commit is deterministic and its effect is observed end to end.

use std::collections::BTreeMap;

use anyhow::Result;
use rstest::rstest;

use super::{
    backend_fixture,
    fake_api::{FakeApi, FakeServer, FakeVolume},
    test_ledger,
};
use crate::{
    backend::{Backend, InstanceHandle, InstanceRequest},
    boot_volume::{
        BootVolumeAllocation,
        BootVolumePlan,
        BootVolumeType,
        CompatibilityDefault,
        RootVolume,
    },
    ownership::{Disposition, ResourceKind, ResourceLedger, ResourceRef},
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

    /// Seeds a stopped server with an attached local root and a detached
    /// local cache, and returns the ledger a create would have recorded.
    fn seed(&self) -> ResourceLedger {
        let root = FakeVolume {
            id: String::from("vol-root"),
            zone: String::from("zone"),
            volume_type: String::from("l_ssd"),
            size: 20_000_000_000,
            attached_to: Some(String::from("srv-1")),
            tags: Vec::new(),
            project: String::new(),
        };
        let cache = FakeVolume {
            id: String::from("vol-cache"),
            zone: String::from("zone"),
            volume_type: String::from("l_ssd"),
            size: 20_000_000_000,
            attached_to: None,
            tags: Vec::new(),
            project: String::new(),
        };
        {
            let mut state = self.api.lock();
            state.instance_volumes.insert(root.id.clone(), root.clone());
            state.instance_volumes.insert(cache.id.clone(), cache);
            state.servers.insert(
                String::from("srv-1"),
                FakeServer {
                    id: String::from("srv-1"),
                    zone: String::from("zone"),
                    project: String::from("proj"),
                    state: String::from("stopped"),
                    tags: Vec::new(),
                    volumes: BTreeMap::from([(String::from("0"), root)]),
                    ips: Vec::new(),
                },
            );
        }
        let ledger = test_ledger();
        ledger
            .record_creation_durable(
                vec![
                    (ResourceRef::server("srv-1", "zone"), Disposition::Owned),
                    (
                        ResourceRef::instance_volume("vol-root", "zone"),
                        Disposition::Owned,
                    ),
                ],
                Some("vol-root"),
            )
            .expect("the in-memory ledger records the created server");
        ledger
    }
}

/// A request that attaches `vol-cache` to the seeded local server.
fn request_with_cache() -> InstanceRequest {
    let mut request = super::base_request();
    request.volume_id = Some(String::from("vol-cache"));
    request
}

/// The handle naming the seeded server and its verified local root.
fn seeded_handle() -> InstanceHandle {
    let plan = BootVolumePlan::new(
        BootVolumeType::Local,
        20_000_000_000,
        CompatibilityDefault::default(),
    );
    InstanceHandle {
        id: String::from("srv-1"),
        zone: String::from("zone"),
        boot_volume: Some(BootVolumeAllocation {
            plan,
            root: RootVolume {
                id: String::from("vol-root"),
                volume_type: BootVolumeType::Local,
                size_bytes: 20_000_000_000,
            },
        }),
    }
}

/// Drives the ambiguous attachment and checks its durable pre-commit state.
async fn attach_with_ambiguous_patch(harness: &Harness, ledger: &ResourceLedger) -> Result<()> {
    let failure = harness
        .backend
        .attach_cache_for_request(&request_with_cache(), &seeded_handle(), ledger)
        .await
        .expect_err("the ambiguous PATCH fails the attachment");
    assert!(
        failure.keep_server,
        "an ambiguous attachment must keep the server"
    );
    assert_eq!(
        ledger.attachment_uncertain().as_deref(),
        Some("vol-cache"),
        "the marker must be durable before the PATCH"
    );
    assert_eq!(
        ledger
            .find(ResourceKind::InstanceVolume, "vol-cache")
            .map(|entry| entry.disposition),
        Some(Disposition::Retained)
    );
    assert!(
        harness.api.has_pending_attachment(),
        "the fake must hold the PATCH until it commits"
    );
    assert!(
        !harness.api.is_attached("vol-cache"),
        "the deferred PATCH must not have applied yet"
    );
    Ok(())
}

/// Checks that the first cleanup keeps the server while the PATCH is pending.
async fn assert_first_cleanup_keeps_server(
    harness: &Harness,
    ledger: &ResourceLedger,
) -> Result<()> {
    let first = harness
        .backend
        .cleanup(ledger)
        .await
        .expect_err("cleanup must keep the server while the PATCH may commit");
    assert!(
        first.residual.iter().any(|residual| {
            residual.resource.id() == "srv-1"
                && residual.cause.contains("attachment outcome is uncertain")
        }),
        "{first:?}"
    );
    assert_eq!(
        harness.api.server_ids(),
        vec![String::from("srv-1")],
        "the server must not be deleted while the attachment is pending"
    );
    assert_eq!(
        ledger.attachment_uncertain().as_deref(),
        Some("vol-cache"),
        "the uncertainty marker must survive for recovery"
    );
    assert!(
        harness.api.has_pending_attachment(),
        "the PATCH must remain pending through cleanup's last server read"
    );
    Ok(())
}

/// Scenario: an attachment PATCH answers 503 but commits after cleanup's last
/// server read.
///
/// Invariant: the first cleanup keeps the server and the uncertainty marker
/// while the PATCH is pending; once committed, recovery observes the cache,
/// detaches and preserves it, clears the marker, and deletes the server.
#[rstest]
#[tokio::test]
async fn a_late_attachment_commit_is_observed_and_detached_by_recovery() -> Result<()> {
    let harness = Harness::new().await?;
    let ledger = harness.seed();
    harness
        .api
        .configure(|knobs| knobs.defer_volume_attach = true);

    attach_with_ambiguous_patch(&harness, &ledger).await?;
    assert_first_cleanup_keeps_server(&harness, &ledger).await?;

    harness.api.commit_pending_attachment();
    harness
        .api
        .configure(|knobs| knobs.defer_volume_attach = false);
    assert!(
        harness.api.is_attached("vol-cache"),
        "the late commit must attach the cache"
    );

    let report = harness
        .backend
        .cleanup(&ledger)
        .await
        .expect("recovery observes and detaches the late attachment");
    assert!(
        report
            .removed
            .contains(&ResourceRef::server("srv-1", "zone")),
        "{report:?}"
    );
    assert!(
        report
            .preserved
            .contains(&ResourceRef::instance_volume("vol-cache", "zone")),
        "{report:?}"
    );
    assert_eq!(
        harness.api.server_ids(),
        Vec::<String>::new(),
        "the server must be deleted once the late attachment is resolved"
    );
    assert_eq!(
        harness.api.volume_ids(),
        vec![String::from("vol-cache")],
        "only the preserved cache may remain"
    );
    assert!(!harness.api.is_attached("vol-cache"));
    assert_eq!(ledger.attachment_uncertain(), None);
    Ok(())
}
