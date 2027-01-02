//! Shared harness and postcondition assertions for whole-lifecycle fault tests.
//!
//! Both the create and cleanup calls target the same [`FakeApi`], so each test
//! proves the real `Backend::create` rollback and `Backend::cleanup` path
//! against provider-held state rather than two separate scripted fixtures.
//! Cleanup gets a short reconciliation window: a recorded server that no longer
//! exists must not spend the create budget polling an empty tag listing.

use std::time::Duration;

use anyhow::Result;

use super::super::{
    backend_fixture,
    create_flow::{REQUEST_ZONE, request},
    fake_api::{FakeApi, FakeVolume},
};
use crate::{
    backend::InstanceRequest,
    cleanup::CleanupReport,
    ownership::{Disposition, ResourceKind, ResourceLedger, ResourceRef},
    scaleway::ScalewayBackend,
};

/// A stateful fake provider with the backends used for create and cleanup.
pub(super) struct LifecycleHarness {
    /// The fake provider shared by both backends.
    pub(super) api: FakeApi,
    /// Backend used for the create call, with the default wait budget.
    pub(super) create: ScalewayBackend,
    /// Backend used for cleanup, with a short reconciliation window.
    pub(super) cleanup: ScalewayBackend,
}

impl LifecycleHarness {
    /// Starts the fake and wires both backends to it.
    pub(super) async fn start() -> Result<Self> {
        let api = FakeApi::start().await?;
        let create = wired_backend(&api, Duration::from_secs(5));
        let cleanup = wired_backend(&api, Duration::from_millis(100));
        Ok(Self {
            api,
            create,
            cleanup,
        })
    }
}

/// Builds a backend pointed at `api` with the supplied reconciliation window.
fn wired_backend(api: &FakeApi, wait_timeout: Duration) -> ScalewayBackend {
    let mut backend = backend_fixture();
    backend.instance_api_base = String::from(api.instance_base());
    backend.block_api_base = String::from(api.block_base());
    backend.wait_timeout = wait_timeout;
    backend
}

/// Builds the standard 20 GB SBS create request, applying `change` to it.
pub(super) fn request_with(change: impl FnOnce(&mut InstanceRequest)) -> InstanceRequest {
    let mut request = request();
    change(&mut request);
    request
}

/// Seeds one detached Block Storage cache volume the request will attach.
pub(super) fn seed_block_cache(api: &FakeApi, id: &str) {
    api.lock().block_volumes.insert(
        id.to_owned(),
        FakeVolume {
            id: id.to_owned(),
            zone: String::from(REQUEST_ZONE),
            volume_type: String::from("sbs_volume"),
            size: 20_000_000_000,
            attached_to: None,
            tags: Vec::new(),
            project: String::new(),
        },
    );
}

/// Returns the identifier of the single owned resource of `kind`.
pub(super) fn owned_id(ledger: &ResourceLedger, kind: ResourceKind) -> String {
    ledger
        .entries_with(Disposition::Owned)
        .into_iter()
        .find(|entry| entry.resource.kind() == kind)
        .map(|entry| entry.resource.id().to_owned())
        .expect("the run must record one owned resource of the requested kind")
}

/// Returns the single owned public address identifier the create recorded.
pub(super) fn owned_address(ledger: &ResourceLedger) -> String {
    owned_id(ledger, ResourceKind::PublicIp)
}

/// Returns the single owned SBS root identifier the create recorded.
pub(super) fn owned_root(ledger: &ResourceLedger) -> String {
    owned_id(ledger, ResourceKind::BlockVolume)
}

/// Returns the root volume identifier the provider reports at slot `"0"`.
pub(super) fn provider_root_id(api: &FakeApi) -> String {
    api.lock()
        .servers
        .values()
        .find_map(|server| server.volumes.get("0").map(|volume| volume.id.clone()))
        .expect("the provider must hold a created server with a root volume")
}

/// Asserts the create recorded the server, SBS root, and dynamic address as
/// owned, so cleanup has an identifier for each allocation.
pub(super) fn assert_owned_allocations(ledger: &ResourceLedger) {
    let server = owned_id(ledger, ResourceKind::Server);
    let root = owned_root(ledger);
    let address = ledger
        .find(ResourceKind::PublicIp, &owned_address(ledger))
        .expect("the create must record its dynamic address");
    assert_eq!(address.disposition, Disposition::Owned);
    assert_eq!(address.resource.ip_dynamic(), Some(true));
    assert!(
        ledger.find(ResourceKind::Server, &server).is_some()
            && ledger.find(ResourceKind::BlockVolume, &root).is_some(),
        "the server and SBS root must both be recorded"
    );
}

/// Asserts the create recorded the server and dynamic address as owned but no
/// root volume, because the response was lost.
pub(super) fn assert_owned_allocations_without_root(ledger: &ResourceLedger) {
    let server = owned_id(ledger, ResourceKind::Server);
    assert_eq!(
        ledger
            .find(ResourceKind::Server, &server)
            .map(|entry| entry.disposition),
        Some(Disposition::Owned)
    );
    let address = ledger
        .find(ResourceKind::PublicIp, &owned_address(ledger))
        .expect("the reconciled server reports its dynamic address");
    assert_eq!(address.disposition, Disposition::Owned);
    assert!(
        ledger.entries_of(ResourceKind::BlockVolume).is_empty()
            && ledger.entries_of(ResourceKind::InstanceVolume).is_empty(),
        "a tag-reconciled server must not record a root volume"
    );
    assert!(
        ledger.reported_root_id().is_none(),
        "no root identifier may be invented"
    );
}

/// Asserts the report lists `resource` among its verified removals.
pub(super) fn assert_removed(report: &CleanupReport, resource: &ResourceRef) {
    assert!(
        report.removed.contains(resource),
        "expected {resource} to be reported removed: {report:?}"
    );
}

/// Asserts cleanup deleted `path_prefix` then read it back to prove absence.
pub(super) fn assert_delete_then_read(api: &FakeApi, path_prefix: &str) {
    let requests = api.lock().requests.clone();
    let delete = format!("DELETE {path_prefix}");
    let get = format!("GET {path_prefix}");
    let delete_index = requests
        .iter()
        .position(|request| request.starts_with(&delete))
        .expect("cleanup must send the delete request");
    assert!(
        requests
            .iter()
            .skip(delete_index + 1)
            .any(|request| request.starts_with(&get)),
        "cleanup must verify {path_prefix} is absent after deleting it: {requests:?}"
    );
}

/// Asserts a path prefix was never targeted by a delete request.
pub(super) fn assert_never_deleted(api: &FakeApi, path_prefix: &str) {
    let delete = format!("DELETE {path_prefix}");
    let requests = api.lock().requests.clone();
    assert!(
        !requests.iter().any(|request| request.starts_with(&delete)),
        "{path_prefix} must not be deleted: {requests:?}"
    );
}

/// Asserts cleanup reports the owned SBS root and address removed, then
/// verifies the provider holds nothing.
pub(super) fn assert_root_and_address_removed(
    harness: &LifecycleHarness,
    report: &CleanupReport,
    root: &str,
    address: &str,
) {
    assert_removed(report, &ResourceRef::block_volume(root, REQUEST_ZONE));
    assert_removed(report, &ResourceRef::public_ip(address, REQUEST_ZONE, true));
    assert_delete_then_read(
        &harness.api,
        &format!("/block/v1/zones/{REQUEST_ZONE}/volumes/{root}"),
    );
    assert_delete_then_read(
        &harness.api,
        &format!("/instance/v1/zones/{REQUEST_ZONE}/ips/{address}"),
    );
    assert_provider_empty(&harness.api);
}

/// Asserts the provider holds no server, volume, or public address.
pub(super) fn assert_provider_empty(api: &FakeApi) {
    assert!(
        api.server_ids().is_empty(),
        "no server may remain: {:?}",
        api.server_ids()
    );
    assert!(
        api.volume_ids().is_empty(),
        "no Instances volume may remain: {:?}",
        api.volume_ids()
    );
    assert!(
        api.block_volume_ids().is_empty(),
        "no Block Storage volume may remain: {:?}",
        api.block_volume_ids()
    );
    assert!(
        api.ip_ids().is_empty(),
        "no public address may remain: {:?}",
        api.ip_ids()
    );
}

/// Asserts only the retained cache remains in the Block Storage map.
pub(super) fn assert_provider_empty_except_cache(api: &FakeApi) {
    assert!(api.server_ids().is_empty(), "the server must disappear");
    assert!(
        api.volume_ids().is_empty(),
        "no Instances volume may remain"
    );
    assert!(api.ip_ids().is_empty(), "the owned address must disappear");
    assert_eq!(
        api.block_volume_ids(),
        vec![String::from("vol-cache")],
        "only the retained cache may remain"
    );
}
