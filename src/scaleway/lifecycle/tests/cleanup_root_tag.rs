//! Root tagging failures during cleanup keep the root recoverable.
//!
//! Before deleting a server, cleanup stamps the installed production identity
//! onto the owned root volume so a later teardown failure cannot strand an
//! untagged volume outside the expiry sweep's reach. When that tag write fails,
//! cleanup must report the root as residual, leave it in place, and block every
//! server deletion so the volume and its server remain discoverable.

use std::time::{Duration, UNIX_EPOCH};

use anyhow::{Context, Result};
use rstest::rstest;
use uuid::Uuid;

use super::{
    backend_fixture,
    fake_api::{FakeApi, FakeServer, FakeVolume},
};
use crate::{
    backend::Backend,
    ownership::{AllocationScope, Disposition, ResourceKind, ResourceLedger, ResourceRef},
    scaleway::RunIdentity,
};

/// Builds a production identity for the tagging-failure case.
fn identity() -> Result<RunIdentity> {
    RunIdentity::with_run_id(
        Uuid::from_u128(0x27),
        UNIX_EPOCH + Duration::from_hours(500_000),
    )
    .context("the test expiry is representable")
}

/// Seeds one stopped server with a tagged root volume and dynamic address.
fn seed_server(api: &FakeApi) {
    let mut state = api.lock();
    let root = FakeVolume {
        id: String::from("vol-root"),
        zone: String::from("zone"),
        volume_type: String::from("l_ssd"),
        size: 20_000_000_000,
        attached_to: Some(String::from("srv-1")),
        tags: Vec::new(),
        project: String::from("proj"),
    };
    state.instance_volumes.insert(root.id.clone(), root.clone());
    state.servers.insert(
        String::from("srv-1"),
        FakeServer {
            id: String::from("srv-1"),
            zone: String::from("zone"),
            project: String::from("proj"),
            state: String::from("stopped"),
            tags: Vec::new(),
            volumes: std::collections::BTreeMap::from([(String::from("0"), root)]),
            ips: Vec::new(),
        },
    );
}

/// Builds a ledger that owns the server and records `vol-root` as the
/// create-time root.
fn owned_ledger() -> ResourceLedger {
    let ledger = ResourceLedger::in_memory(AllocationScope::new("zone", "proj"));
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
        .expect("the in-memory ledger persists");
    ledger
}

/// Scenario: the provider rejects the root tag write during cleanup.
///
/// Invariant: cleanup reports the root as residual, the root and server both
/// remain at the provider, and the server deletion is never attempted.
#[rstest]
#[tokio::test]
async fn a_root_tag_failure_keeps_the_root_recoverable_and_blocks_server_delete() -> Result<()> {
    let api = FakeApi::start().await?;
    seed_server(&api);
    api.configure(|knobs| knobs.fail_root_tag = true);
    let mut base_backend = backend_fixture();
    base_backend.instance_api_base = String::from(api.instance_base());
    base_backend.block_api_base = String::from(api.block_base());
    let backend = base_backend.with_run_identity(identity()?);
    let ledger = owned_ledger();

    let failure = backend
        .cleanup(&ledger)
        .await
        .expect_err("a rejected root tag keeps the root residual");

    assert!(
        failure
            .residual
            .iter()
            .any(|residual| residual.resource.id() == "vol-root"),
        "the root must be reported residual: {failure:?}"
    );
    assert!(
        failure
            .residual
            .iter()
            .any(|residual| residual.resource.id() == "srv-1"),
        "the blocked server must be reported residual: {failure:?}"
    );
    assert_eq!(
        api.server_ids(),
        vec![String::from("srv-1")],
        "the server must not be deleted while its root is untagged"
    );
    assert_eq!(
        api.volume_ids(),
        vec![String::from("vol-root")],
        "the root volume must remain for a later sweep"
    );
    let state = api.lock();
    assert!(
        state
            .requests
            .iter()
            .all(|request| !request.starts_with("DELETE /instance/v1/zones/zone/servers/srv-1")),
        "no server DELETE may be issued: {:?}",
        state.requests
    );
    assert_eq!(
        ledger
            .find(ResourceKind::InstanceVolume, "vol-root")
            .map(|entry| entry.disposition),
        Some(Disposition::Owned),
        "the root stays owned in the ledger"
    );
    Ok(())
}

/// Scenario: the root is tagged, the server is deleted, and the root delete
/// fails.
///
/// Invariant: the surviving root keeps the production identity tags so the
/// expiry sweep can still discover it, and it is reported residual.
#[rstest]
#[tokio::test]
async fn a_root_delete_failure_after_server_delete_keeps_the_root_tagged_and_reported() -> Result<()>
{
    let api = FakeApi::start().await?;
    seed_server(&api);
    // Detach the root in the fake so deleting the server leaves it behind for
    // the denied volume delete to act on.
    api.lock()
        .instance_volumes
        .get_mut("vol-root")
        .expect("the seeded root must exist")
        .attached_to = None;
    api.configure(|knobs| knobs.deny_instance_volume_delete = true);
    let mut base_backend = backend_fixture();
    base_backend.instance_api_base = String::from(api.instance_base());
    base_backend.block_api_base = String::from(api.block_base());
    let run_identity = identity()?;
    let backend = base_backend.with_run_identity(run_identity.clone());
    let ledger = owned_ledger();

    let failure = backend
        .cleanup(&ledger)
        .await
        .expect_err("a denied root delete leaves the root residual");

    assert!(
        failure
            .residual
            .iter()
            .any(|residual| residual.resource.id() == "vol-root"),
        "the surviving root must be reported residual: {failure:?}"
    );
    assert!(
        api.server_ids().is_empty(),
        "the server must be deleted once the root is tagged: {:?}",
        api.server_ids()
    );
    let state = api.lock();
    let root = state
        .instance_volumes
        .get("vol-root")
        .context("the surviving root must remain at the provider")?;
    assert_eq!(
        root.tags,
        run_identity.tags(),
        "the surviving root must carry the exact production tags"
    );
    assert!(
        state.requests.iter().any(|request| {
            request.starts_with("PATCH /instance/v1/zones/zone/volumes/vol-root")
        }),
        "the root must be tagged before deletion: {:?}",
        state.requests
    );
    Ok(())
}

/// Scenario: the root tag write answers 404 while the root still exists.
///
/// Invariant: a 404 is not proof of absence, so cleanup confirms presence,
/// reports the root residual, and blocks server deletion to keep the untagged
/// root discoverable.
#[rstest]
#[tokio::test]
async fn a_not_found_root_tag_with_the_root_present_blocks_server_delete() -> Result<()> {
    let api = FakeApi::start().await?;
    seed_server(&api);
    api.configure(|knobs| knobs.not_found_root_tag = true);
    let mut base_backend = backend_fixture();
    base_backend.instance_api_base = String::from(api.instance_base());
    base_backend.block_api_base = String::from(api.block_base());
    let backend = base_backend.with_run_identity(identity()?);
    let ledger = owned_ledger();

    let failure = backend
        .cleanup(&ledger)
        .await
        .expect_err("a 404 tag write with the root still present keeps it residual");

    assert!(
        failure
            .residual
            .iter()
            .any(|residual| residual.resource.id() == "vol-root"),
        "the root must be reported residual: {failure:?}"
    );
    assert!(
        failure
            .residual
            .iter()
            .any(|residual| residual.resource.id() == "srv-1"),
        "the blocked server must be reported residual: {failure:?}"
    );
    assert_eq!(
        api.server_ids(),
        vec![String::from("srv-1")],
        "the server must not be deleted while its untagged root still exists"
    );
    Ok(())
}
